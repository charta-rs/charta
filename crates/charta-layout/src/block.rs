//! Block formatting context (BFC), box model, margin collapsing, and
//! fragmentation-first line-level pagination with `orphans`/`widows` and `break-*`.

use std::collections::HashMap;
use std::path::Path;

use charta_css::{
    BookmarkLevel, BookmarkState, BorderSide, BorderStyle, Borders, BoxShadow, BoxSizing,
    BreakRule, Color, ComputedStyle, ContentItem, ContentValue, CornerRadii, CounterStyle, Display,
    ListStyleImage, ListStylePosition, ListStyleType, PageStyle, Position, Pt, SizeValue,
    StyleTree, TransformOp, TransformOrigin, Visibility, compute_transform_matrix,
    is_identity_affine,
};
use charta_dom::{Document, ElementData, NodeData, NodeId};
use parley::{FontContext as ParleyFontContext, LayoutContext};

use crate::accessibility::{DomTagMap, build_struct_tree, extract_document_metadata};
use crate::inline::{
    ActiveDecorations, InlineItem, TextBrush, shape_inline_items, shape_inline_items_with_indent,
};
use crate::media::{
    ReplacedNode, build_img_node, build_svg_node, compute_object_fit, load_image_src,
    resolve_background_layers, resolve_replaced_content_size,
};
use crate::paged::{
    PageTrackingState, collapse_ws, evaluate_node_content_items, extract_page_links_and_resolve,
    render_all_page_margin_boxes,
};
use crate::table::{
    TableNode, build_table_node, layout_table_paginated, measure_table_height,
    measure_table_min_start_height,
};
use crate::taffy_layout::{
    FlexGridNode, build_flex_grid_node, is_flex_or_grid, layout_flex_grid_paginated,
    measure_flex_grid_height, measure_flex_grid_min_start_height,
};
use crate::{
    ArtifactKind, BookmarkItem, Fragment, FragmentKind, FragmentTag, ImageSource, LayoutDocument,
    LayoutError, LayoutTimings, NamedAnchor, PageFragment, Rect, ResolvedBackgroundLayer,
    ShapedLine, StructNodeId, StructTree, WorkerFontSync,
};

/// Resolved outside list marker rendered in the left gutter of a `display: list-item` block.
#[derive(Debug, Clone)]
pub(crate) enum ListMarker {
    Text {
        text: String,
        style: Box<ComputedStyle>,
        struct_node: Option<StructNodeId>,
    },
    Image {
        source: ImageSource,
        width: Pt,
        height: Pt,
        tag: FragmentTag,
    },
}

/// Active `<ol>` / `<ul>` list context for computing list-item ordinals and HTML `type` overrides.
#[derive(Debug, Clone)]
struct ListContext {
    reversed: bool,
    next_ordinal: i32,
    type_override: Option<ListStyleType>,
}

/// Scoped CSS document counter + list-item numbering environment maintained during block-tree build.
#[derive(Debug, Default, Clone)]
pub(crate) struct CounterEnv {
    scopes: Vec<HashMap<String, i32>>,
    lists: Vec<ListContext>,
}

impl CounterEnv {
    fn push_scope(&mut self, resets: &[(String, i32)]) {
        let mut map = HashMap::new();
        for (name, val) in resets {
            if !name.eq_ignore_ascii_case("page") && !name.eq_ignore_ascii_case("pages") {
                map.insert(name.to_ascii_lowercase(), *val);
            }
        }
        self.scopes.push(map);
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn apply_increments(&mut self, incs: &[(String, i32)]) {
        for (name, delta) in incs {
            if name.eq_ignore_ascii_case("page") || name.eq_ignore_ascii_case("pages") {
                continue;
            }
            let key = name.to_ascii_lowercase();
            let mut found = false;
            for scope in self.scopes.iter_mut().rev() {
                if let Some(slot) = scope.get_mut(&key) {
                    *slot = slot.saturating_add(*delta);
                    found = true;
                    break;
                }
            }
            if !found {
                if self.scopes.is_empty() {
                    self.scopes.push(HashMap::new());
                }
                if let Some(top) = self.scopes.last_mut() {
                    top.insert(key, *delta);
                }
            }
        }
    }

    fn get(&self, name: &str) -> i32 {
        let key = name.to_ascii_lowercase();
        for scope in self.scopes.iter().rev() {
            if let Some(&val) = scope.get(&key) {
                return val;
            }
        }
        0
    }

    fn push_list(&mut self, doc: &Document, list_id: NodeId, el: &ElementData) {
        let is_ol = el.tag.eq_ignore_ascii_case("ol");
        let reversed = is_ol && el.attr("reversed").is_some();
        let next_ordinal =
            if let Some(start) = el.attr("start").and_then(|s| s.trim().parse::<i32>().ok()) {
                start
            } else if reversed {
                let count = doc
                    .children(list_id)
                    .filter(|&cid| {
                        doc.element(cid)
                            .is_some_and(|c| c.tag.eq_ignore_ascii_case("li"))
                    })
                    .count();
                i32::try_from(count).unwrap_or(1)
            } else {
                1
            };
        let type_override = if is_ol {
            match el.attr("type").map(str::trim) {
                Some("1") => Some(ListStyleType::Decimal),
                Some("a") => Some(ListStyleType::LowerAlpha),
                Some("A") => Some(ListStyleType::UpperAlpha),
                Some("i") => Some(ListStyleType::LowerRoman),
                Some("I") => Some(ListStyleType::UpperRoman),
                _ => None,
            }
        } else {
            match el
                .attr("type")
                .map(|t| t.trim().to_ascii_lowercase())
                .as_deref()
            {
                Some("disc") => Some(ListStyleType::Disc),
                Some("circle") => Some(ListStyleType::Circle),
                Some("square") => Some(ListStyleType::Square),
                Some("none") => Some(ListStyleType::None),
                _ => None,
            }
        };
        self.lists.push(ListContext {
            reversed,
            next_ordinal,
            type_override,
        });
    }

    fn pop_list(&mut self) {
        self.lists.pop();
    }

    fn next_list_item(&mut self, el: Option<&ElementData>) -> (i32, Option<ListStyleType>) {
        let explicit_val = el
            .and_then(|e| e.attr("value"))
            .and_then(|v| v.trim().parse::<i32>().ok());
        if let Some(ctx) = self.lists.last_mut() {
            let ordinal = explicit_val.unwrap_or(ctx.next_ordinal);
            ctx.next_ordinal = if ctx.reversed {
                ordinal.saturating_sub(1)
            } else {
                ordinal.saturating_add(1)
            };
            (ordinal, ctx.type_override.clone())
        } else {
            (explicit_val.unwrap_or(1), None)
        }
    }
}

/// Evaluates `::before` / `::after` `ContentValue` into text (or `None` if not generated).
pub(crate) fn evaluate_pseudo_content(
    doc: &Document,
    elem_id: NodeId,
    content: &ContentValue,
    counters: &CounterEnv,
) -> Option<String> {
    let ContentValue::Items(items) = content else {
        return None;
    };
    let mut out = String::new();
    for item in items {
        match item {
            ContentItem::Literal(s) => out.push_str(s),
            ContentItem::Attr(attr_name) => {
                if let Some(el) = doc.element(elem_id)
                    && let Some(val) = el.attr(attr_name)
                {
                    out.push_str(val);
                }
            }
            ContentItem::Counter { name, style } => {
                out.push_str(&style.format(counters.get(name)));
            }
            ContentItem::ContentText => {
                out.push_str(&collapse_ws(&doc.text_content(elem_id)));
            }
            ContentItem::ContentFirstLetter => {
                let raw = doc.text_content(elem_id);
                if let Some(ch) = raw.trim().chars().next() {
                    out.push(ch);
                }
            }
            ContentItem::StringRef { .. } | ContentItem::ElementRef { .. } => {}
        }
    }
    Some(out)
}

/// Builds a block-level [`BlockNode`] representing a `::before` or `::after` pseudo-element.
pub(crate) fn build_pseudo_block(
    doc: &Document,
    elem_id: NodeId,
    pseudo_style: &ComputedStyle,
    elem_tag: FragmentTag,
    base_dir: Option<&Path>,
    counters: &mut CounterEnv,
) -> Option<BlockNode> {
    if !pseudo_style.counter_reset.is_empty() {
        counters.push_scope(&pseudo_style.counter_reset);
    }
    if !pseudo_style.counter_increment.is_empty() {
        counters.apply_increments(&pseudo_style.counter_increment);
    }
    let text = evaluate_pseudo_content(doc, elem_id, &pseudo_style.content, counters);
    if !pseudo_style.counter_reset.is_empty() {
        counters.pop_scope();
    }
    let text = text?;
    let background_layers = resolve_background_layers(pseudo_style, base_dir);
    let mut children = Vec::new();
    if !text.is_empty() {
        let dec = ActiveDecorations::default().merge_with(
            pseudo_style.text_decoration,
            pseudo_style.color,
            1.0,
        );
        let struct_node = match elem_tag {
            FragmentTag::Struct(sid) => Some(sid),
            _ => None,
        };
        children.push(BlockChild::Inline {
            items: vec![InlineItem::Text {
                text,
                style: pseudo_style.clone(),
                preserve_whitespace: pseudo_style.white_space.preserves_spaces(),
                decorations: dec,
                inline_opacity: 1.0,
                link_href: None,
                struct_node,
                link_struct_node: None,
            }],
            style: pseudo_style.clone(),
            tag: elem_tag,
            anchors: Vec::new(),
            string_sets: Vec::new(),
        });
    }
    Some(BlockNode {
        id: None,
        tag: elem_tag,
        style: pseudo_style.clone(),
        background_layers,
        list_marker: None,
        is_hr: false,
        string_sets: Vec::new(),
        bookmark: None,
        children,
    })
}

fn format_list_marker_text(list_type: &ListStyleType, ordinal: i32) -> Option<String> {
    match list_type {
        ListStyleType::None => None,
        ListStyleType::Disc => Some(String::from("\u{2022}")),
        ListStyleType::Circle => Some(String::from("\u{25E6}")),
        ListStyleType::Square => Some(String::from("\u{25AA}")),
        ListStyleType::Decimal => Some(format!("{ordinal}.")),
        ListStyleType::DecimalLeadingZero => Some(format!(
            "{}.",
            CounterStyle::DecimalLeadingZero.format(ordinal)
        )),
        ListStyleType::LowerRoman => Some(format!("{}.", CounterStyle::LowerRoman.format(ordinal))),
        ListStyleType::UpperRoman => Some(format!("{}.", CounterStyle::UpperRoman.format(ordinal))),
        ListStyleType::LowerAlpha => Some(format!("{}.", CounterStyle::LowerAlpha.format(ordinal))),
        ListStyleType::UpperAlpha => Some(format!("{}.", CounterStyle::UpperAlpha.format(ordinal))),
        ListStyleType::Custom(s) => Some(s.clone()),
    }
}

/// Resolved bookmark metadata attached to a layout node before pagination assigns page/y.
#[derive(Debug, Clone)]
pub(crate) struct PendingBookmark {
    pub title: String,
    pub level: u8,
    pub open: bool,
}

/// A block-level layout box built from the DOM and resolved [`StyleTree`].
#[derive(Debug, Clone)]
pub(crate) struct BlockNode {
    pub id: Option<String>,
    pub tag: FragmentTag,
    pub style: ComputedStyle,
    pub background_layers: Vec<ResolvedBackgroundLayer>,
    pub list_marker: Option<ListMarker>,
    pub is_hr: bool,
    pub string_sets: Vec<(String, String)>,
    pub bookmark: Option<PendingBookmark>,
    pub children: Vec<BlockChild>,
}

/// Either a nested block box, a flex/grid container, an HTML table, a replaced image/SVG,
/// a captured `position: running(...)` element, or an anonymous inline formatting context.
#[derive(Debug, Clone)]
pub(crate) enum BlockChild {
    Block(BlockNode),
    FlexGrid(Box<FlexGridNode>),
    Table(TableNode),
    Replaced(ReplacedNode),
    RunningElement {
        name: String,
        block: BlockNode,
    },
    Inline {
        items: Vec<InlineItem>,
        style: ComputedStyle,
        tag: FragmentTag,
        anchors: Vec<String>,
        string_sets: Vec<(String, String)>,
    },
}

fn evaluate_string_sets(
    doc: &Document,
    node_id: NodeId,
    style: &ComputedStyle,
) -> Vec<(String, String)> {
    style
        .string_set
        .iter()
        .map(|entry| {
            let val = evaluate_node_content_items(doc, node_id, &entry.items);
            (entry.name.clone(), val)
        })
        .collect()
}

fn build_pending_bookmark(
    doc: &Document,
    node_id: NodeId,
    style: &ComputedStyle,
) -> Option<PendingBookmark> {
    let BookmarkLevel::Level(level) = style.bookmark_level else {
        return None;
    };
    let title = match &style.bookmark_label {
        Some(items) if items.is_empty() => return None,
        Some(items) => evaluate_node_content_items(doc, node_id, items),
        None => collapse_ws(&doc.text_content(node_id)),
    };
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(PendingBookmark {
        title: trimmed.to_owned(),
        level,
        open: style.bookmark_state == BookmarkState::Open,
    })
}

/// Builds the root block tree from `doc` and `style_tree`, skipping `display: none` subtrees.
pub(crate) fn build_block_tree(
    doc: &Document,
    style_tree: &StyleTree,
    base_dir: Option<&Path>,
    tag_map: &DomTagMap,
) -> BlockNode {
    let start = doc.body().unwrap_or_else(|| doc.root());
    let root_style = style_tree.get(start).clone();
    let root_tag = tag_map.tag_for(start);
    let root_bg_layers = resolve_background_layers(&root_style, base_dir);
    let root_dec =
        ActiveDecorations::default().merge_with(root_style.text_decoration, root_style.color, 1.0);
    let mut counters = CounterEnv::default();
    if !root_style.counter_reset.is_empty() {
        counters.push_scope(&root_style.counter_reset);
    }
    let mut children = Vec::new();
    let mut pending_inlines = Vec::new();
    let mut pending_anchors = Vec::new();
    let mut pending_string_sets = Vec::new();

    if let Some(before) = style_tree.before_style(start) {
        emit_pseudo_into_block(
            doc,
            start,
            before,
            &root_style,
            root_tag,
            root_dec,
            base_dir,
            None,
            &mut counters,
            &mut pending_inlines,
            &mut pending_anchors,
            &mut pending_string_sets,
            &mut children,
        );
    }

    for child_id in doc.children(start) {
        collect_node(
            doc,
            style_tree,
            child_id,
            &root_style,
            root_tag,
            root_style.white_space.preserves_spaces(),
            root_dec,
            1.0,
            base_dir,
            None,
            tag_map,
            &mut counters,
            &mut pending_inlines,
            &mut pending_anchors,
            &mut pending_string_sets,
            &mut children,
        );
    }

    if let Some(after) = style_tree.after_style(start) {
        emit_pseudo_into_block(
            doc,
            start,
            after,
            &root_style,
            root_tag,
            root_dec,
            base_dir,
            None,
            &mut counters,
            &mut pending_inlines,
            &mut pending_anchors,
            &mut pending_string_sets,
            &mut children,
        );
    }

    flush_inlines(
        &mut pending_inlines,
        &mut pending_anchors,
        &mut pending_string_sets,
        &root_style,
        root_tag,
        &mut children,
    );

    BlockNode {
        id: doc
            .element(start)
            .and_then(|el| el.id())
            .map(ToString::to_string),
        tag: root_tag,
        style: root_style,
        background_layers: root_bg_layers,
        list_marker: None,
        is_hr: false,
        string_sets: Vec::new(),
        bookmark: None,
        children,
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_pseudo_into_block(
    doc: &Document,
    elem_id: NodeId,
    pseudo_style: &ComputedStyle,
    container_style: &ComputedStyle,
    elem_tag: FragmentTag,
    parent_dec: ActiveDecorations,
    base_dir: Option<&Path>,
    active_href: Option<&str>,
    counters: &mut CounterEnv,
    pending_inlines: &mut Vec<InlineItem>,
    pending_anchors: &mut Vec<String>,
    pending_string_sets: &mut Vec<(String, String)>,
    out_children: &mut Vec<BlockChild>,
) {
    if pseudo_style.display == Display::Inline {
        if !pseudo_style.counter_reset.is_empty() {
            counters.push_scope(&pseudo_style.counter_reset);
        }
        if !pseudo_style.counter_increment.is_empty() {
            counters.apply_increments(&pseudo_style.counter_increment);
        }
        let text = evaluate_pseudo_content(doc, elem_id, &pseudo_style.content, counters);
        if !pseudo_style.counter_reset.is_empty() {
            counters.pop_scope();
        }
        if let Some(text) = text
            && !text.is_empty()
        {
            let dec = parent_dec.merge_with(
                pseudo_style.text_decoration,
                pseudo_style.color,
                pseudo_style.opacity,
            );
            let struct_node = match elem_tag {
                FragmentTag::Struct(sid) => Some(sid),
                _ => None,
            };
            pending_inlines.push(InlineItem::Text {
                text,
                style: pseudo_style.clone(),
                preserve_whitespace: pseudo_style.white_space.preserves_spaces(),
                decorations: dec,
                inline_opacity: pseudo_style.opacity,
                link_href: active_href.map(ToString::to_string),
                struct_node,
                link_struct_node: None,
            });
        }
    } else if let Some(block) =
        build_pseudo_block(doc, elem_id, pseudo_style, elem_tag, base_dir, counters)
    {
        flush_inlines(
            pending_inlines,
            pending_anchors,
            pending_string_sets,
            container_style,
            elem_tag,
            out_children,
        );
        out_children.push(BlockChild::Block(block));
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn collect_node(
    doc: &Document,
    style_tree: &StyleTree,
    node_id: NodeId,
    container_style: &ComputedStyle,
    container_tag: FragmentTag,
    preserve_ws: bool,
    active_dec: ActiveDecorations,
    inline_opacity: f32,
    base_dir: Option<&Path>,
    active_href: Option<&str>,
    tag_map: &DomTagMap,
    counters: &mut CounterEnv,
    pending_inlines: &mut Vec<InlineItem>,
    pending_anchors: &mut Vec<String>,
    pending_string_sets: &mut Vec<(String, String)>,
    out_children: &mut Vec<BlockChild>,
) {
    let style = style_tree.get(node_id);
    match &doc.get(node_id).data {
        NodeData::Element(el) => {
            if style.display == Display::None {
                return;
            }
            if let Position::Running(name) = &style.position {
                flush_inlines(
                    pending_inlines,
                    pending_anchors,
                    pending_string_sets,
                    container_style,
                    container_tag,
                    out_children,
                );
                let mut block = build_block_element_with_ctx(
                    doc,
                    style_tree,
                    node_id,
                    preserve_ws || style.white_space.preserves_spaces(),
                    active_dec,
                    base_dir,
                    active_href,
                    tag_map,
                    counters,
                );
                block.style.position = Position::Static;
                out_children.push(BlockChild::RunningElement {
                    name: name.clone(),
                    block,
                });
                return;
            }

            let next_href = if el.tag.eq_ignore_ascii_case("a") {
                el.attr("href").or(active_href)
            } else {
                active_href
            };

            if el.tag.eq_ignore_ascii_case("br") {
                pending_inlines.push(InlineItem::LineBreak {
                    style: style.clone(),
                });
                return;
            }
            if el.tag.eq_ignore_ascii_case("hr") {
                flush_inlines(
                    pending_inlines,
                    pending_anchors,
                    pending_string_sets,
                    container_style,
                    container_tag,
                    out_children,
                );
                let mut hr_style = style.clone();
                if hr_style.borders.top.style == BorderStyle::None
                    && hr_style.borders.bottom.style == BorderStyle::None
                {
                    hr_style.borders.top = BorderSide {
                        width: Pt(0.75),
                        style: BorderStyle::Solid,
                        color: Color::rgb(156, 163, 175),
                    };
                }
                if hr_style.margin.top.raw() == 0.0 && hr_style.margin.bottom.raw() == 0.0 {
                    hr_style.margin.top = Pt(6.0);
                    hr_style.margin.bottom = Pt(6.0);
                }
                out_children.push(BlockChild::Block(BlockNode {
                    id: el.id().map(ToString::to_string),
                    tag: FragmentTag::Artifact(ArtifactKind::Layout),
                    style: hr_style,
                    background_layers: Vec::new(),
                    list_marker: None,
                    is_hr: true,
                    string_sets: Vec::new(),
                    bookmark: None,
                    children: Vec::new(),
                }));
                return;
            }
            if el.tag.eq_ignore_ascii_case("img") {
                flush_inlines(
                    pending_inlines,
                    pending_anchors,
                    pending_string_sets,
                    container_style,
                    container_tag,
                    out_children,
                );
                if let Some(replaced) =
                    build_img_node(doc, style_tree, node_id, base_dir, next_href, tag_map)
                {
                    out_children.push(BlockChild::Replaced(replaced));
                }
                return;
            }
            if el.tag.eq_ignore_ascii_case("svg") {
                flush_inlines(
                    pending_inlines,
                    pending_anchors,
                    pending_string_sets,
                    container_style,
                    container_tag,
                    out_children,
                );
                if let Some(replaced) = build_svg_node(doc, style_tree, node_id, next_href, tag_map)
                {
                    out_children.push(BlockChild::Replaced(replaced));
                }
                return;
            }

            let child_preserve = preserve_ws || style.white_space.preserves_spaces();

            if style.display == Display::Inline {
                if let Some(id) = el.id() {
                    pending_anchors.push(id.to_owned());
                }
                if !style.string_set.is_empty() {
                    pending_string_sets.extend(evaluate_string_sets(doc, node_id, style));
                }
                let next_opacity = (inline_opacity * style.opacity).clamp(0.0, 1.0);
                let next_dec =
                    active_dec.merge_with(style.text_decoration, style.color, next_opacity);
                let pushed_counter = !style.counter_reset.is_empty();
                if pushed_counter {
                    counters.push_scope(&style.counter_reset);
                }
                if !style.counter_increment.is_empty() {
                    counters.apply_increments(&style.counter_increment);
                }
                collect_inline_subtree(
                    doc,
                    style_tree,
                    node_id,
                    container_tag,
                    child_preserve,
                    next_dec,
                    next_opacity,
                    base_dir,
                    next_href,
                    tag_map,
                    counters,
                    pending_inlines,
                    pending_anchors,
                    pending_string_sets,
                    out_children,
                );
                if pushed_counter {
                    counters.pop_scope();
                }
            } else if is_flex_or_grid(style.display) {
                flush_inlines(
                    pending_inlines,
                    pending_anchors,
                    pending_string_sets,
                    container_style,
                    container_tag,
                    out_children,
                );
                let fg = build_flex_grid_node(
                    doc,
                    style_tree,
                    node_id,
                    child_preserve,
                    base_dir,
                    next_href,
                    tag_map,
                );
                out_children.push(BlockChild::FlexGrid(Box::new(fg)));
            } else if style.display == Display::Table {
                flush_inlines(
                    pending_inlines,
                    pending_anchors,
                    pending_string_sets,
                    container_style,
                    container_tag,
                    out_children,
                );
                let table = build_table_node(
                    doc,
                    style_tree,
                    node_id,
                    child_preserve,
                    base_dir,
                    next_href,
                    tag_map,
                );
                out_children.push(BlockChild::Table(table));
            } else {
                flush_inlines(
                    pending_inlines,
                    pending_anchors,
                    pending_string_sets,
                    container_style,
                    container_tag,
                    out_children,
                );
                let block = build_block_element_with_ctx(
                    doc,
                    style_tree,
                    node_id,
                    child_preserve,
                    active_dec,
                    base_dir,
                    next_href,
                    tag_map,
                    counters,
                );
                out_children.push(BlockChild::Block(block));
            }
        }
        NodeData::Text(raw) => {
            if !raw.is_empty() {
                let struct_node = match tag_map.tag_for(node_id) {
                    FragmentTag::Struct(sid) => Some(sid),
                    _ => None,
                };
                pending_inlines.push(InlineItem::Text {
                    text: raw.clone(),
                    style: style.clone(),
                    preserve_whitespace: preserve_ws || style.white_space.preserves_spaces(),
                    decorations: active_dec,
                    inline_opacity,
                    link_href: active_href.map(ToString::to_string),
                    struct_node,
                    link_struct_node: tag_map.link_node_for(node_id),
                });
            }
        }
        NodeData::Document | NodeData::DocumentFragment => {
            for child_id in doc.children(node_id) {
                collect_node(
                    doc,
                    style_tree,
                    child_id,
                    container_style,
                    container_tag,
                    preserve_ws,
                    active_dec,
                    inline_opacity,
                    base_dir,
                    active_href,
                    tag_map,
                    counters,
                    pending_inlines,
                    pending_anchors,
                    pending_string_sets,
                    out_children,
                );
            }
        }
        NodeData::Doctype { .. }
        | NodeData::Comment(_)
        | NodeData::ProcessingInstruction { .. } => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_inline_subtree(
    doc: &Document,
    style_tree: &StyleTree,
    elem_id: NodeId,
    container_tag: FragmentTag,
    preserve_ws: bool,
    active_dec: ActiveDecorations,
    inline_opacity: f32,
    base_dir: Option<&Path>,
    active_href: Option<&str>,
    tag_map: &DomTagMap,
    counters: &mut CounterEnv,
    pending_inlines: &mut Vec<InlineItem>,
    pending_anchors: &mut Vec<String>,
    pending_string_sets: &mut Vec<(String, String)>,
    out_children: &mut Vec<BlockChild>,
) {
    let elem_style = style_tree.get(elem_id);
    let elem_tag = tag_map.tag_for(elem_id);

    if let Some(before) = style_tree.before_style(elem_id) {
        emit_pseudo_into_block(
            doc,
            elem_id,
            before,
            elem_style,
            elem_tag,
            active_dec,
            base_dir,
            active_href,
            counters,
            pending_inlines,
            pending_anchors,
            pending_string_sets,
            out_children,
        );
    }

    for child_id in doc.children(elem_id) {
        collect_node(
            doc,
            style_tree,
            child_id,
            elem_style,
            container_tag,
            preserve_ws,
            active_dec,
            inline_opacity,
            base_dir,
            active_href,
            tag_map,
            counters,
            pending_inlines,
            pending_anchors,
            pending_string_sets,
            out_children,
        );
    }

    if let Some(after) = style_tree.after_style(elem_id) {
        emit_pseudo_into_block(
            doc,
            elem_id,
            after,
            elem_style,
            elem_tag,
            active_dec,
            base_dir,
            active_href,
            counters,
            pending_inlines,
            pending_anchors,
            pending_string_sets,
            out_children,
        );
    }
}

pub(crate) fn build_block_element(
    doc: &Document,
    style_tree: &StyleTree,
    elem_id: NodeId,
    preserve_ws: bool,
    base_dir: Option<&Path>,
    active_href: Option<&str>,
    tag_map: &DomTagMap,
) -> BlockNode {
    let mut counters = CounterEnv::default();
    build_block_element_with_ctx(
        doc,
        style_tree,
        elem_id,
        preserve_ws,
        ActiveDecorations::default(),
        base_dir,
        active_href,
        tag_map,
        &mut counters,
    )
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn build_block_element_with_ctx(
    doc: &Document,
    style_tree: &StyleTree,
    elem_id: NodeId,
    preserve_ws: bool,
    parent_dec: ActiveDecorations,
    base_dir: Option<&Path>,
    active_href: Option<&str>,
    tag_map: &DomTagMap,
    counters: &mut CounterEnv,
) -> BlockNode {
    let style = style_tree.get(elem_id).clone();
    let elem_tag = tag_map.tag_for(elem_id);
    let el = doc.element(elem_id);
    let next_href = if el.is_some_and(|e| e.tag.eq_ignore_ascii_case("a")) {
        el.and_then(|e| e.attr("href")).or(active_href)
    } else {
        active_href
    };
    let background_layers = resolve_background_layers(&style, base_dir);
    let elem_dec = parent_dec.merge_with(style.text_decoration, style.color, 1.0);

    let pushed_counter = !style.counter_reset.is_empty();
    if pushed_counter {
        counters.push_scope(&style.counter_reset);
    }
    if !style.counter_increment.is_empty() {
        counters.apply_increments(&style.counter_increment);
    }

    let is_list_container =
        el.is_some_and(|e| e.tag.eq_ignore_ascii_case("ol") || e.tag.eq_ignore_ascii_case("ul"));
    if is_list_container && let Some(list_el) = el {
        counters.push_list(doc, elem_id, list_el);
    }

    let mut children = Vec::new();
    let mut pending_inlines = Vec::new();
    let mut pending_anchors = Vec::new();
    let mut pending_string_sets = Vec::new();
    let mut list_marker: Option<ListMarker> = None;

    if style.display == Display::ListItem {
        let (ordinal, type_override) = counters.next_list_item(el);
        let label_struct = tag_map.list_label_for(elem_id);
        let marker_tag = label_struct.map_or(elem_tag, FragmentTag::Struct);

        let image_marker = match &style.list_style_image {
            ListStyleImage::Url(url) => {
                load_image_src(url.trim(), base_dir).map(|(src, nw, nh)| {
                    let max_h = style.font_size.raw().max(6.0);
                    let (w, h) = if nh.raw() > max_h && nh.raw() > 0.0 {
                        let scale = max_h / nh.raw();
                        (Pt(nw.raw() * scale), Pt(max_h))
                    } else {
                        (nw, nh)
                    };
                    ListMarker::Image {
                        source: src,
                        width: w,
                        height: h,
                        tag: marker_tag,
                    }
                })
            }
            ListStyleImage::None => None,
        };

        if let Some(img_marker) = image_marker {
            list_marker = Some(img_marker);
        } else {
            let effective_type = type_override.as_ref().unwrap_or(&style.list_style_type);
            if let Some(marker_text) = format_list_marker_text(effective_type, ordinal) {
                match style.list_style_position {
                    ListStylePosition::Inside => {
                        let inline_text = match effective_type {
                            ListStyleType::Custom(_) => marker_text,
                            _ => format!("{marker_text} "),
                        };
                        pending_inlines.push(InlineItem::Text {
                            text: inline_text,
                            style: style.clone(),
                            preserve_whitespace: true,
                            decorations: ActiveDecorations::default(),
                            inline_opacity: 1.0,
                            link_href: None,
                            struct_node: label_struct,
                            link_struct_node: None,
                        });
                    }
                    ListStylePosition::Outside => {
                        list_marker = Some(ListMarker::Text {
                            text: marker_text,
                            style: Box::new(style.clone()),
                            struct_node: label_struct,
                        });
                    }
                }
            }
        }
    }

    if let Some(before) = style_tree.before_style(elem_id) {
        emit_pseudo_into_block(
            doc,
            elem_id,
            before,
            &style,
            elem_tag,
            elem_dec,
            base_dir,
            next_href,
            counters,
            &mut pending_inlines,
            &mut pending_anchors,
            &mut pending_string_sets,
            &mut children,
        );
    }

    let child_preserve = preserve_ws || style.white_space.preserves_spaces();
    for child_id in doc.children(elem_id) {
        collect_node(
            doc,
            style_tree,
            child_id,
            &style,
            elem_tag,
            child_preserve,
            elem_dec,
            1.0,
            base_dir,
            next_href,
            tag_map,
            counters,
            &mut pending_inlines,
            &mut pending_anchors,
            &mut pending_string_sets,
            &mut children,
        );
    }

    if let Some(after) = style_tree.after_style(elem_id) {
        emit_pseudo_into_block(
            doc,
            elem_id,
            after,
            &style,
            elem_tag,
            elem_dec,
            base_dir,
            next_href,
            counters,
            &mut pending_inlines,
            &mut pending_anchors,
            &mut pending_string_sets,
            &mut children,
        );
    }

    flush_inlines(
        &mut pending_inlines,
        &mut pending_anchors,
        &mut pending_string_sets,
        &style,
        elem_tag,
        &mut children,
    );

    if is_list_container {
        counters.pop_list();
    }
    if pushed_counter {
        counters.pop_scope();
    }

    let string_sets = evaluate_string_sets(doc, elem_id, &style);
    let bookmark = build_pending_bookmark(doc, elem_id, &style);

    BlockNode {
        id: el.and_then(|e| e.id()).map(ToString::to_string),
        tag: elem_tag,
        style,
        background_layers,
        list_marker,
        is_hr: false,
        string_sets,
        bookmark,
        children,
    }
}

fn flush_inlines(
    pending: &mut Vec<InlineItem>,
    pending_anchors: &mut Vec<String>,
    pending_string_sets: &mut Vec<(String, String)>,
    block_style: &ComputedStyle,
    block_tag: FragmentTag,
    out_children: &mut Vec<BlockChild>,
) {
    if pending.is_empty() && pending_anchors.is_empty() && pending_string_sets.is_empty() {
        return;
    }
    let has_meaningful_content = pending.iter().any(|item| match item {
        InlineItem::LineBreak { .. } => true,
        InlineItem::Text {
            text,
            preserve_whitespace,
            style,
            ..
        } => {
            *preserve_whitespace
                || style.white_space.preserves_spaces()
                || (style.white_space.preserves_newlines() && text.contains('\n'))
                || !text.trim().is_empty()
        }
    });
    if has_meaningful_content || !pending_anchors.is_empty() || !pending_string_sets.is_empty() {
        out_children.push(BlockChild::Inline {
            items: std::mem::take(pending),
            style: block_style.clone(),
            tag: block_tag,
            anchors: std::mem::take(pending_anchors),
            string_sets: std::mem::take(pending_string_sets),
        });
    } else {
        pending.clear();
        pending_anchors.clear();
        pending_string_sets.clear();
    }
}

/// Active container box (chrome, clip, opacity, or 2D transform) being sliced across pages.
pub(crate) struct ActiveBox {
    x: Pt,
    width: Pt,
    background: Color,
    background_layers: Vec<ResolvedBackgroundLayer>,
    borders: Borders,
    border_radius: CornerRadii,
    box_shadows: Vec<BoxShadow>,
    has_box_chrome: bool,
    clips: bool,
    opacity: f32,
    transform: Vec<TransformOp>,
    transform_origin: TransformOrigin,
    slice_start_y: Pt,
    box_frag_idx: Option<usize>,
    clip_frag_idx: Option<usize>,
    transform_frag_idx: Option<usize>,
    is_continuation: bool,
}

fn inner_padding_clip(rect: Rect, borders: Borders, radii: CornerRadii) -> (Rect, CornerRadii) {
    let bw = borders.widths();
    let clip_rect = Rect {
        x: Pt(rect.x.raw() + bw.left.raw()),
        y: Pt(rect.y.raw() + bw.top.raw()),
        width: Pt((rect.width.raw() - bw.horizontal().raw()).max(0.0)),
        height: Pt((rect.height.raw() - bw.vertical().raw()).max(0.0)),
    };
    let clip_radii = CornerRadii {
        top_left: Pt((radii.top_left.raw() - bw.left.raw().max(bw.top.raw())).max(0.0)),
        top_right: Pt((radii.top_right.raw() - bw.right.raw().max(bw.top.raw())).max(0.0)),
        bottom_right: Pt((radii.bottom_right.raw() - bw.right.raw().max(bw.bottom.raw())).max(0.0)),
        bottom_left: Pt((radii.bottom_left.raw() - bw.left.raw().max(bw.bottom.raw())).max(0.0)),
    };
    (clip_rect, clip_radii)
}

fn emit_active_box_open(fragments: &mut Vec<Fragment>, active: &mut ActiveBox, origin_y: Pt) {
    let y = Pt(origin_y.raw() + active.slice_start_y.raw());
    let base_rect = Rect {
        x: active.x,
        y,
        width: active.width,
        height: Pt::ZERO,
    };

    active.transform_frag_idx = if active.transform.is_empty() {
        None
    } else {
        let idx = fragments.len();
        fragments.push(Fragment {
            rect: base_rect,
            kind: FragmentKind::PushTransform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
            tag: FragmentTag::None,
        });
        Some(idx)
    };

    if active.opacity < 1.0 {
        fragments.push(Fragment {
            rect: base_rect,
            kind: FragmentKind::PushOpacity(active.opacity),
            tag: FragmentTag::None,
        });
    }

    active.box_frag_idx = if active.has_box_chrome {
        let idx = fragments.len();
        fragments.push(Fragment {
            rect: base_rect,
            kind: FragmentKind::Box {
                background: active.background,
                background_layers: Vec::new(),
                borders: Borders::default(),
                border_radius: CornerRadii::default(),
                box_shadows: Vec::new(),
            },
            tag: FragmentTag::Artifact(ArtifactKind::Layout),
        });
        Some(idx)
    } else {
        None
    };

    active.clip_frag_idx = if active.clips {
        let idx = fragments.len();
        fragments.push(Fragment {
            rect: base_rect,
            kind: FragmentKind::PushClip {
                radii: CornerRadii::default(),
            },
            tag: FragmentTag::None,
        });
        Some(idx)
    } else {
        None
    };
}

fn finalize_active_box_slice(
    fragments: &mut Vec<Fragment>,
    active: &ActiveBox,
    origin_y: Pt,
    slice_height: Pt,
    is_closing: bool,
) {
    let y = Pt(origin_y.raw() + active.slice_start_y.raw());
    let rect = Rect {
        x: active.x,
        y,
        width: active.width,
        height: slice_height,
    };
    let borders = Borders {
        top: if active.is_continuation {
            BorderSide::default()
        } else {
            active.borders.top
        },
        right: active.borders.right,
        bottom: if is_closing {
            active.borders.bottom
        } else {
            BorderSide::default()
        },
        left: active.borders.left,
    };
    let radii = CornerRadii {
        top_left: if active.is_continuation {
            Pt::ZERO
        } else {
            active.border_radius.top_left
        },
        top_right: if active.is_continuation {
            Pt::ZERO
        } else {
            active.border_radius.top_right
        },
        bottom_right: if is_closing {
            active.border_radius.bottom_right
        } else {
            Pt::ZERO
        },
        bottom_left: if is_closing {
            active.border_radius.bottom_left
        } else {
            Pt::ZERO
        },
    };

    if let Some(b_idx) = active.box_frag_idx {
        fragments[b_idx] = Fragment {
            rect,
            kind: FragmentKind::Box {
                background: active.background,
                background_layers: active.background_layers.clone(),
                borders,
                border_radius: radii,
                box_shadows: active.box_shadows.clone(),
            },
            tag: FragmentTag::Artifact(ArtifactKind::Layout),
        };
    }

    if let Some(c_idx) = active.clip_frag_idx {
        let (clip_rect, clip_radii) = inner_padding_clip(rect, borders, radii);
        fragments[c_idx] = Fragment {
            rect: clip_rect,
            kind: FragmentKind::PushClip { radii: clip_radii },
            tag: FragmentTag::None,
        };
        fragments.push(Fragment {
            rect: Rect::default(),
            kind: FragmentKind::PopClip,
            tag: FragmentTag::None,
        });
    }

    if active.opacity < 1.0 {
        fragments.push(Fragment {
            rect: Rect::default(),
            kind: FragmentKind::PopOpacity,
            tag: FragmentTag::None,
        });
    }

    if let Some(t_idx) = active.transform_frag_idx {
        let matrix = compute_transform_matrix(
            &active.transform,
            active.transform_origin,
            rect.x.raw(),
            rect.y.raw(),
            rect.width.raw(),
            rect.height.raw(),
        );
        fragments[t_idx] = Fragment {
            rect,
            kind: FragmentKind::PushTransform(matrix),
            tag: FragmentTag::None,
        };
        fragments.push(Fragment {
            rect: Rect::default(),
            kind: FragmentKind::PopTransform,
            tag: FragmentTag::None,
        });
    }
}

/// Fragmentation-first page flow cursor and container stack.
pub(crate) struct Paginator<'a> {
    pub(crate) pages: Vec<PageFragment>,
    current_page_idx: usize,
    pub(crate) base_page: PageStyle,
    style_tree: &'a StyleTree,
    current_page_name: Option<String>,
    max_pages: usize,
    pub(crate) cursor_y: Pt,
    pub(crate) pending_margin_bottom: Pt,
    pub(crate) page_has_content: bool,
    pub(crate) active_boxes: Vec<ActiveBox>,
    pub(crate) font_cx: &'a mut ParleyFontContext,
    pub(crate) worker_sync: WorkerFontSync,
    pub(crate) layout_cx: LayoutContext<TextBrush>,
    pub(crate) tracking: PageTrackingState,
    pub(crate) anchors: Vec<NamedAnchor>,
    pub(crate) anchor_map: HashMap<String, (usize, Pt, Pt)>,
    pub(crate) bookmarks: Vec<BookmarkItem>,
    pub(crate) explicit_links: Vec<(usize, Rect, String, Option<StructNodeId>)>,
    pub(crate) timings: LayoutTimings,
}

impl<'a> Paginator<'a> {
    fn new(
        style_tree: &'a StyleTree,
        max_pages: usize,
        font_cx: &'a mut ParleyFontContext,
        worker_sync: WorkerFontSync,
    ) -> Result<Self, LayoutError> {
        if max_pages == 0 {
            return Err(LayoutError::PageBudgetExceeded { limit: 0 });
        }
        let page_1_style = style_tree.resolve_page(1, None, false).page;
        Ok(Self {
            pages: vec![PageFragment {
                page_number: 1,
                page_name: None,
                is_blank: false,
                style: page_1_style,
                fragments: Vec::new(),
                links: Vec::new(),
            }],
            current_page_idx: 0,
            base_page: page_1_style,
            style_tree,
            current_page_name: None,
            max_pages,
            cursor_y: Pt::ZERO,
            pending_margin_bottom: Pt::ZERO,
            page_has_content: false,
            active_boxes: Vec::new(),
            font_cx,
            worker_sync,
            layout_cx: LayoutContext::new(),
            tracking: PageTrackingState::default(),
            anchors: Vec::new(),
            anchor_map: HashMap::new(),
            bookmarks: Vec::new(),
            explicit_links: Vec::new(),
            timings: LayoutTimings::default(),
        })
    }

    pub(crate) fn record_anchor(&mut self, name: &str, x: Pt, y: Pt) {
        if name.is_empty() || self.anchor_map.contains_key(name) {
            return;
        }
        let page_index = self.current_page_idx;
        self.anchor_map.insert(name.to_owned(), (page_index, x, y));
        self.anchors.push(NamedAnchor {
            name: name.to_owned(),
            page_index,
            x,
            y,
        });
    }

    pub(crate) fn record_bookmark(&mut self, bm: &PendingBookmark, x: Pt, y: Pt) {
        self.bookmarks.push(BookmarkItem {
            title: bm.title.clone(),
            level: bm.level,
            page_index: self.current_page_idx,
            x,
            y,
            open: bm.open,
        });
    }

    pub(crate) fn record_element_counter_reset(&mut self, style: &ComputedStyle) {
        if let Some((_, val)) = style
            .counter_reset
            .iter()
            .rev()
            .find(|(name, _)| name.eq_ignore_ascii_case("page"))
        {
            self.tracking
                .record_page_counter_reset(self.current_page_idx, *val);
        }
    }

    /// Switches the active named page if `target` differs from the current page's name.
    ///
    /// If the current page already contains content, starts a new page with `target`;
    /// otherwise re-resolves the current empty page in-place.
    pub(crate) fn switch_page_name(&mut self, target: Option<&str>) -> Result<bool, LayoutError> {
        if target == self.current_page_name.as_deref() {
            return Ok(false);
        }
        self.current_page_name = target.map(ToString::to_string);
        if self.page_has_content {
            self.new_page()?;
        } else {
            let page_num = self.pages[self.current_page_idx].page_number;
            let resolved = self.style_tree.resolve_page(page_num, target, false).page;
            self.pages[self.current_page_idx].page_name = self.current_page_name.clone();
            self.pages[self.current_page_idx].style = resolved;
            self.base_page = resolved;
        }
        Ok(true)
    }

    /// Executes a forced page break (`always`, `left`, or `right`), inserting a `:blank`
    /// page if needed to land on the required even (left) or odd (right) page parity.
    pub(crate) fn apply_forced_break(&mut self, rule: BreakRule) -> Result<(), LayoutError> {
        match rule {
            BreakRule::Auto | BreakRule::Avoid => Ok(()),
            BreakRule::Always => {
                if self.page_has_content {
                    self.new_page()?;
                }
                Ok(())
            }
            BreakRule::Left => {
                if self.page_has_content {
                    self.new_page()?;
                }
                if self.current_page().page_number % 2 != 0 {
                    self.mark_current_page_blank();
                    self.new_page()?;
                }
                Ok(())
            }
            BreakRule::Right => {
                if self.page_has_content {
                    self.new_page()?;
                }
                if self.current_page().page_number % 2 != 1 {
                    self.mark_current_page_blank();
                    self.new_page()?;
                }
                Ok(())
            }
        }
    }

    fn mark_current_page_blank(&mut self) {
        let idx = self.current_page_idx;
        let page_num = self.pages[idx].page_number;
        let page_name = self.pages[idx].page_name.clone();
        let blank_style = self
            .style_tree
            .resolve_page(page_num, page_name.as_deref(), true)
            .page;
        self.pages[idx].is_blank = true;
        self.pages[idx].style = blank_style;
    }

    pub(crate) const fn current_page_index(&self) -> usize {
        self.current_page_idx
    }

    pub(crate) fn set_cursor(&mut self, page_idx: usize, cursor_y: Pt, page_has_content: bool) {
        self.current_page_idx = page_idx.min(self.pages.len().saturating_sub(1));
        self.cursor_y = cursor_y;
        self.pending_margin_bottom = Pt::ZERO;
        self.page_has_content = page_has_content;
    }

    /// Finalizes `saved_boxes` across a multi-column band spanning `start_page..=end_page`
    /// and restores them into `self.active_boxes` positioned at `end_page`.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn restore_boxes_after_band(
        &mut self,
        mut saved_boxes: Vec<ActiveBox>,
        start_page: usize,
        end_page: usize,
    ) {
        if end_page > start_page {
            let start_origin_y = self.pages[start_page].style.margin.top;
            let start_content_h = self.pages[start_page].style.content_height();
            for active in saved_boxes.iter().rev() {
                let slice_height =
                    Pt((start_content_h.raw() - active.slice_start_y.raw()).max(0.0));
                finalize_active_box_slice(
                    &mut self.pages[start_page].fragments,
                    active,
                    start_origin_y,
                    slice_height,
                    false,
                );
            }

            for page in &mut self.pages[(start_page + 1)..end_page] {
                let mid_origin_y = page.style.margin.top;
                let mid_h = page.style.content_height();
                let mut prefix = Vec::new();
                let mut suffix = Vec::new();
                for active in &saved_boxes {
                    let borders = Borders {
                        top: BorderSide::default(),
                        right: active.borders.right,
                        bottom: BorderSide::default(),
                        left: active.borders.left,
                    };
                    let rect = Rect {
                        x: active.x,
                        y: mid_origin_y,
                        width: active.width,
                        height: mid_h,
                    };
                    if !active.transform.is_empty() {
                        let mat = compute_transform_matrix(
                            &active.transform,
                            active.transform_origin,
                            rect.x.raw(),
                            rect.y.raw(),
                            rect.width.raw(),
                            rect.height.raw(),
                        );
                        prefix.push(Fragment {
                            rect,
                            kind: FragmentKind::PushTransform(mat),
                            tag: FragmentTag::None,
                        });
                    }
                    if active.opacity < 1.0 {
                        prefix.push(Fragment {
                            rect,
                            kind: FragmentKind::PushOpacity(active.opacity),
                            tag: FragmentTag::None,
                        });
                    }
                    if active.has_box_chrome {
                        prefix.push(Fragment {
                            rect,
                            kind: FragmentKind::Box {
                                background: active.background,
                                background_layers: active.background_layers.clone(),
                                borders,
                                border_radius: CornerRadii::default(),
                                box_shadows: active.box_shadows.clone(),
                            },
                            tag: FragmentTag::Artifact(ArtifactKind::Layout),
                        });
                    }
                    if active.clips {
                        let (clip_rect, clip_radii) =
                            inner_padding_clip(rect, borders, CornerRadii::default());
                        prefix.push(Fragment {
                            rect: clip_rect,
                            kind: FragmentKind::PushClip { radii: clip_radii },
                            tag: FragmentTag::None,
                        });
                    }
                }
                for active in saved_boxes.iter().rev() {
                    if active.clips {
                        suffix.push(Fragment {
                            rect: Rect::default(),
                            kind: FragmentKind::PopClip,
                            tag: FragmentTag::None,
                        });
                    }
                    if active.opacity < 1.0 {
                        suffix.push(Fragment {
                            rect: Rect::default(),
                            kind: FragmentKind::PopOpacity,
                            tag: FragmentTag::None,
                        });
                    }
                    if !active.transform.is_empty() {
                        suffix.push(Fragment {
                            rect: Rect::default(),
                            kind: FragmentKind::PopTransform,
                            tag: FragmentTag::None,
                        });
                    }
                }
                if !prefix.is_empty() {
                    let existing = std::mem::take(&mut page.fragments);
                    page.fragments = prefix;
                    page.fragments.extend(existing);
                    page.fragments.extend(suffix);
                }
            }

            let end_origin_y = self.pages[end_page].style.margin.top;
            let mut end_prefix = Vec::new();
            for active in &mut saved_boxes {
                active.slice_start_y = Pt::ZERO;
                active.is_continuation = true;
                emit_active_box_open(&mut end_prefix, active, end_origin_y);
            }
            if !end_prefix.is_empty() {
                let existing = std::mem::take(&mut self.pages[end_page].fragments);
                self.pages[end_page].fragments = end_prefix;
                self.pages[end_page].fragments.extend(existing);
            }
        }
        self.active_boxes = saved_boxes;
    }

    pub(crate) fn current_page(&self) -> &PageFragment {
        &self.pages[self.current_page_idx]
    }

    pub(crate) fn current_page_mut(&mut self) -> &mut PageFragment {
        &mut self.pages[self.current_page_idx]
    }

    fn content_height(&self) -> Pt {
        self.current_page().style.content_height()
    }

    pub(crate) fn content_origin(&self) -> (Pt, Pt) {
        let style = self.current_page().style;
        (style.margin.left, style.margin.top)
    }

    pub(crate) fn remaining_height(&self) -> f32 {
        (self.content_height().raw() - self.cursor_y.raw()).max(0.0)
    }

    /// Advances to a fresh page (or reuses an already-allocated next page during multi-column flow),
    /// slicing any currently open container boxes cleanly.
    pub(crate) fn new_page(&mut self) -> Result<(), LayoutError> {
        // Finalize open box slices on the outgoing page in reverse (innermost-first) order
        // so clip/opacity/transform stacks unwind strictly LIFO.
        let outgoing_origin_y = self.current_page().style.margin.top;
        let outgoing_cursor = self.cursor_y;
        let page_idx = self.current_page_idx;
        for active in self.active_boxes.iter().rev() {
            let slice_height = Pt((outgoing_cursor.raw() - active.slice_start_y.raw()).max(0.0));
            finalize_active_box_slice(
                &mut self.pages[page_idx].fragments,
                active,
                outgoing_origin_y,
                slice_height,
                false,
            );
        }

        if self.current_page_idx + 1 < self.pages.len() {
            self.current_page_idx += 1;
        } else {
            if self.pages.len() >= self.max_pages {
                return Err(LayoutError::PageBudgetExceeded {
                    limit: self.max_pages,
                });
            }

            let next_page_num = self.pages.len() + 1;
            let next_style = self
                .style_tree
                .resolve_page(next_page_num, self.current_page_name.as_deref(), false)
                .page;
            self.base_page = next_style;
            self.pages.push(PageFragment {
                page_number: next_page_num,
                page_name: self.current_page_name.clone(),
                is_blank: false,
                style: next_style,
                fragments: Vec::new(),
                links: Vec::new(),
            });
            self.current_page_idx = self.pages.len() - 1;
        }

        self.cursor_y = Pt::ZERO;
        // CSS Fragmentation Level 3: adjoined margins truncate to 0 at an unforced page break.
        self.pending_margin_bottom = Pt::ZERO;
        self.page_has_content = false;

        // Open continuation slices for every enclosing container box on the new page (outermost-first).
        let new_origin_y = self.pages[self.current_page_idx].style.margin.top;
        let new_page_idx = self.current_page_idx;
        for active in &mut self.active_boxes {
            active.slice_start_y = Pt::ZERO;
            active.is_continuation = true;
            emit_active_box_open(
                &mut self.pages[new_page_idx].fragments,
                active,
                new_origin_y,
            );
        }

        Ok(())
    }

    pub(crate) fn apply_collapsed_margin(&mut self, top_margin: Pt) {
        if !self.page_has_content && self.cursor_y.raw() == 0.0 {
            self.pending_margin_bottom = Pt::ZERO;
            return;
        }
        let gap = collapse_margins(self.pending_margin_bottom, top_margin);
        self.cursor_y = Pt(self.cursor_y.raw() + gap.raw());
        self.pending_margin_bottom = Pt::ZERO;
    }

    pub(crate) fn peek_collapsed_margin(&self, top_margin: Pt) -> f32 {
        if !self.page_has_content && self.cursor_y.raw() == 0.0 {
            return 0.0;
        }
        collapse_margins(self.pending_margin_bottom, top_margin).raw()
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn layout_block(
        &mut self,
        block: &BlockNode,
        mut container_x: Pt,
        mut container_width: Pt,
        is_root: bool,
    ) -> Result<(), LayoutError> {
        let style = &block.style;

        let initial_origin_x = self.current_page().style.margin.left;
        let initial_content_w = self.current_page().style.content_width();
        let matches_page_box = (container_x.raw() - initial_origin_x.raw()).abs() < 0.05
            && (container_width.raw() - initial_content_w.raw()).abs() < 0.05;

        if !is_root {
            // 1. Honor CSS named page transitions (`page: <name>`).
            let switched = self.switch_page_name(style.page.as_deref())?;
            // 2. Honor `break-before: always | left | right`.
            self.apply_forced_break(style.break_before)?;
            if (switched || style.break_before.is_forced()) && matches_page_box {
                container_x = self.current_page().style.margin.left;
                container_width = self.current_page().style.content_width();
            }
        }

        let border_widths = style.borders.widths();
        let h_chrome = border_widths.horizontal().raw() + style.padding.horizontal().raw();

        // Check `break-inside: avoid` or minimum starting height to avoid empty slivers.
        if !is_root && self.page_has_content {
            let margin_gap = self.peek_collapsed_margin(style.margin.top);
            let remaining = self.remaining_height();
            let page_h = self.current_page().style.content_height().raw();

            if style.break_inside == BreakRule::Avoid {
                let full_h = self.measure_block_height(block, container_width);
                if margin_gap + full_h > remaining && full_h <= page_h {
                    self.new_page()?;
                    if matches_page_box {
                        container_x = self.current_page().style.margin.left;
                        container_width = self.current_page().style.content_width();
                    }
                }
            } else {
                let min_start = self.measure_min_start_height(block, container_width);
                if min_start > 0.0 && margin_gap + min_start > remaining && min_start <= page_h {
                    self.new_page()?;
                    if matches_page_box {
                        container_x = self.current_page().style.margin.left;
                        container_width = self.current_page().style.content_width();
                    }
                }
            }
        }

        let avail_border_box = (container_width.raw() - style.margin.horizontal().raw()).max(1.0);
        let mut border_box_w =
            if !is_root && let Some(spec_w) = style.width.resolve(container_width) {
                let raw = match style.box_sizing {
                    BoxSizing::BorderBox => spec_w.raw(),
                    BoxSizing::ContentBox => spec_w.raw() + h_chrome,
                };
                raw.min(avail_border_box).max(1.0)
            } else {
                avail_border_box
            };
        if !is_root && let Some(max_w) = style.max_width.resolve(container_width) {
            let cap = match style.box_sizing {
                BoxSizing::BorderBox => max_w.raw(),
                BoxSizing::ContentBox => max_w.raw() + h_chrome,
            };
            border_box_w = border_box_w.min(cap.max(1.0));
        }
        let border_box_width = Pt(border_box_w);
        let border_box_x = if !is_root && style.margin_left_auto && style.margin_right_auto {
            Pt(container_x.raw()
                + ((container_width.raw() - border_box_width.raw()).max(0.0)) * 0.5)
        } else if !is_root && style.margin_left_auto {
            let right_edge = container_x.raw() + container_width.raw() - style.margin.right.raw();
            Pt((right_edge - border_box_width.raw()).max(container_x.raw()))
        } else {
            Pt(container_x.raw() + style.margin.left.raw())
        };
        let content_x =
            Pt(border_box_x.raw() + border_widths.left.raw() + style.padding.left.raw());
        let content_width = Pt((border_box_width.raw()
            - border_widths.horizontal().raw()
            - style.padding.horizontal().raw())
        .max(1.0));

        if !is_root {
            self.apply_collapsed_margin(style.margin.top);

            let at_page_start = !self.page_has_content;
            let (_, origin_y) = self.content_origin();
            let top_y = Pt(origin_y.raw() + self.cursor_y.raw());

            if let Some(id) = &block.id {
                self.record_anchor(id, border_box_x, top_y);
            }
            if let Some(bm) = &block.bookmark {
                self.record_bookmark(bm, border_box_x, top_y);
            }
            for (name, val) in &block.string_sets {
                self.tracking.record_string_set(
                    self.current_page_idx,
                    name.clone(),
                    val.clone(),
                    at_page_start,
                );
            }
            self.record_element_counter_reset(style);
        }

        let has_layer = has_active_layer(style, &block.background_layers);
        let top_chrome = border_widths.top.raw() + style.padding.top.raw();
        let bottom_chrome = border_widths.bottom.raw() + style.padding.bottom.raw();
        let block_start_page = self.current_page_idx;
        let block_start_y = self.cursor_y;

        if has_layer {
            self.open_box_slice(
                border_box_x,
                border_box_width,
                style,
                &block.background_layers,
            );
        }

        if top_chrome > 0.0 {
            self.cursor_y = Pt(self.cursor_y.raw() + top_chrome);
            self.pending_margin_bottom = Pt::ZERO;
            self.page_has_content = true;
        }

        if let Some(marker) = &block.list_marker {
            self.place_outside_list_marker(marker, content_x);
        }

        if block.is_hr {
            self.cursor_y = Pt(self.cursor_y.raw() + 1.0);
            self.page_has_content = true;
        } else {
            self.layout_children(&block.children, content_x, content_width, is_root)?;
        }

        // Flush any trailing child margin inside a box that has bottom padding or border.
        if bottom_chrome > 0.0 {
            if self.pending_margin_bottom.raw() > 0.0 {
                self.cursor_y = Pt(self.cursor_y.raw() + self.pending_margin_bottom.raw());
                self.pending_margin_bottom = Pt::ZERO;
            }
            self.cursor_y = Pt(self.cursor_y.raw() + bottom_chrome);
            self.page_has_content = true;
        }

        // Apply explicit CSS `height`, `min-height`, and `max-height` when the block did not split.
        if !is_root && self.current_page_idx == block_start_page {
            let natural_h = (self.cursor_y.raw() - block_start_y.raw()).max(0.0);
            let target_h =
                resolve_block_target_height(style, natural_h, top_chrome + bottom_chrome);
            if (target_h - natural_h).abs() > 0.01 {
                self.cursor_y = Pt(block_start_y.raw() + target_h);
                if target_h > 0.0 {
                    self.page_has_content = true;
                }
            }
        }

        if has_layer {
            self.close_box_slice();
        }

        if !is_root {
            self.pending_margin_bottom =
                collapse_margins(self.pending_margin_bottom, style.margin.bottom);
            if style.break_after.is_forced() && self.page_has_content {
                self.apply_forced_break(style.break_after)?;
            }
        }

        Ok(())
    }

    fn place_outside_list_marker(&mut self, marker: &ListMarker, content_x: Pt) {
        let (_, origin_y) = self.content_origin();
        let top_y = Pt(origin_y.raw() + self.cursor_y.raw());
        match marker {
            ListMarker::Text {
                text,
                style,
                struct_node,
            } => {
                if style.visibility != Visibility::Visible {
                    return;
                }
                let mut marker_style = (**style).clone();
                marker_style.text_indent = charta_css::TextIndent::default();
                let item = InlineItem::Text {
                    text: text.clone(),
                    style: marker_style.clone(),
                    preserve_whitespace: true,
                    decorations: ActiveDecorations::default(),
                    inline_opacity: 1.0,
                    link_href: None,
                    struct_node: *struct_node,
                    link_struct_node: None,
                };
                let lines = shape_inline_items_with_indent(
                    &[item],
                    &marker_style,
                    false,
                    Pt(1000.0),
                    self.font_cx,
                    &mut self.layout_cx,
                );
                if let Some(first_line) = lines.into_iter().next() {
                    let advance: f32 = first_line.runs.iter().map(|r| r.advance.raw()).sum();
                    let gap = (style.font_size.raw() * 0.45).max(3.5);
                    let marker_x = Pt(content_x.raw() - gap - advance);
                    let tag = struct_node.map_or(
                        FragmentTag::Artifact(ArtifactKind::Layout),
                        FragmentTag::Struct,
                    );
                    self.current_page_mut().fragments.push(Fragment {
                        rect: Rect {
                            x: marker_x,
                            y: top_y,
                            width: Pt(advance),
                            height: first_line.height,
                        },
                        kind: FragmentKind::TextLine {
                            runs: first_line.runs,
                            baseline: first_line.baseline,
                        },
                        tag,
                    });
                }
            }
            ListMarker::Image {
                source,
                width,
                height,
                tag,
            } => {
                let gap = 4.0_f32;
                let marker_x = Pt(content_x.raw() - gap - width.raw());
                self.current_page_mut().fragments.push(Fragment {
                    rect: Rect {
                        x: marker_x,
                        y: Pt(top_y.raw() + 2.0),
                        width: *width,
                        height: *height,
                    },
                    kind: FragmentKind::Image {
                        source: source.clone(),
                        clip_rect: None,
                    },
                    tag: *tag,
                });
            }
        }
    }

    pub(crate) fn open_box_slice(
        &mut self,
        x: Pt,
        width: Pt,
        style: &ComputedStyle,
        background_layers: &[ResolvedBackgroundLayer],
    ) {
        let origin_y = self.current_page().style.margin.top;
        let slice_start_y = self.cursor_y;
        let has_box_chrome =
            style.visibility == Visibility::Visible && has_visible_box(style, background_layers);
        let mut active = ActiveBox {
            x,
            width,
            background: style.background_color,
            background_layers: background_layers.to_vec(),
            borders: style.borders,
            border_radius: style.border_radius,
            box_shadows: style.box_shadows.clone(),
            has_box_chrome,
            clips: style.overflow_x.clips() || style.overflow_y.clips(),
            opacity: style.opacity.clamp(0.0, 1.0),
            transform: style.transform.clone(),
            transform_origin: style.transform_origin,
            slice_start_y,
            box_frag_idx: None,
            clip_frag_idx: None,
            transform_frag_idx: None,
            is_continuation: false,
        };
        emit_active_box_open(
            &mut self.current_page_mut().fragments,
            &mut active,
            origin_y,
        );
        self.active_boxes.push(active);
    }

    pub(crate) fn close_box_slice(&mut self) {
        if let Some(active) = self.active_boxes.pop() {
            let origin_y = self.current_page().style.margin.top;
            let slice_height = Pt((self.cursor_y.raw() - active.slice_start_y.raw()).max(0.0));
            finalize_active_box_slice(
                &mut self.current_page_mut().fragments,
                &active,
                origin_y,
                slice_height,
                true,
            );
        }
    }

    /// Lays out a replaced element (`<img>` or inline `<svg>`) as an atomic block-level fragment.
    pub(crate) fn layout_replaced(
        &mut self,
        replaced: &ReplacedNode,
        mut container_x: Pt,
        mut container_width: Pt,
    ) -> Result<(), LayoutError> {
        let style = &replaced.style;
        if self.switch_page_name(style.page.as_deref())? || style.break_before.is_forced() {
            self.apply_forced_break(style.break_before)?;
            container_x = self.current_page().style.margin.left;
            container_width = self.current_page().style.content_width();
        }

        let (total_h, mut frags) =
            layout_replaced_unpaginated(replaced, container_x, container_width);

        if self.page_has_content {
            let margin_gap = self.peek_collapsed_margin(style.margin.top);
            let page_h = self.current_page().style.content_height().raw();
            if margin_gap + total_h > self.remaining_height() + 0.05 && total_h <= page_h + 0.05 {
                self.new_page()?;
            }
        }

        self.apply_collapsed_margin(style.margin.top);
        let (_, origin_y) = self.content_origin();
        let top_y = origin_y.raw() + self.cursor_y.raw();
        crate::table::translate_fragments(&mut frags, 0.0, top_y);
        if let Some(id) = &replaced.id {
            self.record_anchor(id, container_x, Pt(top_y));
        }
        if let Some(href) = &replaced.link_href
            && style.visibility == Visibility::Visible
            && let Some(first_frag) = frags.iter().find(|f| {
                matches!(
                    f.kind,
                    FragmentKind::Image { .. } | FragmentKind::Box { .. }
                )
            })
        {
            self.explicit_links.push((
                self.current_page_idx,
                first_frag.rect,
                href.clone(),
                replaced.link_struct_node,
            ));
        }
        self.current_page_mut().fragments.extend(frags);
        self.cursor_y = Pt(self.cursor_y.raw() + total_h);
        self.page_has_content = true;
        self.pending_margin_bottom =
            collapse_margins(self.pending_margin_bottom, style.margin.bottom);

        if style.break_after.is_forced() && self.page_has_content {
            self.apply_forced_break(style.break_after)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    fn layout_children(
        &mut self,
        children: &[BlockChild],
        content_x: Pt,
        content_width: Pt,
        is_root: bool,
    ) -> Result<(), LayoutError> {
        let mut seen_flow_child = false;
        for (i, child) in children.iter().enumerate() {
            let (cur_x, cur_w) = if is_root {
                (
                    self.current_page().style.margin.left,
                    self.current_page().style.content_width(),
                )
            } else {
                (content_x, content_width)
            };

            match child {
                BlockChild::RunningElement { name, block } => {
                    let at_page_start = !self.page_has_content;
                    self.tracking.record_running(
                        self.current_page_idx,
                        name.clone(),
                        block.clone(),
                        at_page_start,
                    );
                }
                BlockChild::Block(child_block) => {
                    // Honor `break-after: avoid` (keep headings attached to their following sibling).
                    if child_block.style.break_after == BreakRule::Avoid
                        && self.page_has_content
                        && child_block.style.page.as_deref() == self.current_page_name.as_deref()
                        && !child_block.style.break_before.is_forced()
                        && let Some(next_sibling) = children.get(i + 1)
                    {
                        let margin_gap = self.peek_collapsed_margin(child_block.style.margin.top);
                        let this_h = self.measure_block_height(child_block, cur_w);
                        let next_margin = match next_sibling {
                            BlockChild::Block(nb) => collapse_margins(
                                child_block.style.margin.bottom,
                                nb.style.margin.top,
                            )
                            .raw(),
                            BlockChild::FlexGrid(nf) => collapse_margins(
                                child_block.style.margin.bottom,
                                nf.style.margin.top,
                            )
                            .raw(),
                            BlockChild::Table(nt) => collapse_margins(
                                child_block.style.margin.bottom,
                                nt.style.margin.top,
                            )
                            .raw(),
                            BlockChild::Replaced(nr) => collapse_margins(
                                child_block.style.margin.bottom,
                                nr.style.margin.top,
                            )
                            .raw(),
                            BlockChild::Inline { .. } | BlockChild::RunningElement { .. } => {
                                child_block.style.margin.bottom.raw()
                            }
                        };
                        let next_min_h = match next_sibling {
                            BlockChild::Block(nb) => self.measure_min_start_height(nb, cur_w),
                            BlockChild::FlexGrid(nf) => measure_flex_grid_min_start_height(
                                nf,
                                cur_w,
                                self.font_cx,
                                &mut self.layout_cx,
                            ),
                            BlockChild::Table(nt) => measure_table_min_start_height(
                                nt,
                                cur_w,
                                self.font_cx,
                                &mut self.layout_cx,
                            ),
                            BlockChild::Replaced(nr) => measure_replaced_height(nr, cur_w),
                            BlockChild::Inline { items, style, .. } => {
                                self.measure_inline_min_height(items, style, cur_w)
                            }
                            BlockChild::RunningElement { .. } => 0.0,
                        };
                        let keep_total = margin_gap + this_h + next_margin + next_min_h;
                        let page_h = self.current_page().style.content_height().raw();
                        if keep_total > self.remaining_height() && keep_total <= page_h {
                            self.new_page()?;
                        }
                    }

                    let (bx, bw) = if is_root {
                        (
                            self.current_page().style.margin.left,
                            self.current_page().style.content_width(),
                        )
                    } else {
                        (cur_x, cur_w)
                    };
                    self.layout_block(child_block, bx, bw, false)?;
                    seen_flow_child = true;
                }
                BlockChild::FlexGrid(fg_node) => {
                    layout_flex_grid_paginated(self, fg_node, cur_x, cur_w)?;
                    seen_flow_child = true;
                }
                BlockChild::Table(table_node) => {
                    layout_table_paginated(self, table_node, cur_x, cur_w)?;
                    seen_flow_child = true;
                }
                BlockChild::Replaced(replaced_node) => {
                    self.layout_replaced(replaced_node, cur_x, cur_w)?;
                    seen_flow_child = true;
                }
                BlockChild::Inline {
                    items,
                    style,
                    tag,
                    anchors,
                    string_sets,
                } => {
                    let apply_indent = !seen_flow_child;
                    self.layout_inline_block(
                        items,
                        style,
                        apply_indent,
                        *tag,
                        anchors,
                        string_sets,
                        cur_x,
                        cur_w,
                    )?;
                    seen_flow_child = true;
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    fn layout_inline_block(
        &mut self,
        items: &[InlineItem],
        style: &ComputedStyle,
        apply_text_indent: bool,
        inline_tag: FragmentTag,
        anchors: &[String],
        string_sets: &[(String, String)],
        content_x: Pt,
        content_width: Pt,
    ) -> Result<(), LayoutError> {
        let lines = shape_inline_items_with_indent(
            items,
            style,
            apply_text_indent,
            content_width,
            self.font_cx,
            &mut self.layout_cx,
        );
        if lines.is_empty() {
            if !anchors.is_empty() || !string_sets.is_empty() {
                let (_, origin_y) = self.content_origin();
                let top_y = Pt(origin_y.raw() + self.cursor_y.raw());
                for id in anchors {
                    self.record_anchor(id, content_x, top_y);
                }
                let at_start = !self.page_has_content;
                for (name, val) in string_sets {
                    self.tracking.record_string_set(
                        self.current_page_idx,
                        name.clone(),
                        val.clone(),
                        at_start,
                    );
                }
            }
            return Ok(());
        }

        // Flush any preceding block's bottom margin before placing inline lines.
        if self.pending_margin_bottom.raw() > 0.0 && self.page_has_content {
            self.cursor_y = Pt(self.cursor_y.raw() + self.pending_margin_bottom.raw());
            self.pending_margin_bottom = Pt::ZERO;
        }

        let orphans = usize::from(style.orphans.max(1));
        let widows = usize::from(style.widows.max(1));

        let mut recorded_meta = false;
        let mut idx = 0;
        while idx < lines.len() {
            let remaining_lines = lines.len() - idx;
            let remaining_h = self.remaining_height();
            let fit_count = count_fitting_lines(&lines[idx..], remaining_h);

            if fit_count == remaining_lines {
                if !recorded_meta {
                    let (_, origin_y) = self.content_origin();
                    let top_y = Pt(origin_y.raw() + self.cursor_y.raw());
                    for id in anchors {
                        self.record_anchor(id, content_x, top_y);
                    }
                    let at_start = !self.page_has_content;
                    for (name, val) in string_sets {
                        self.tracking.record_string_set(
                            self.current_page_idx,
                            name.clone(),
                            val.clone(),
                            at_start,
                        );
                    }
                }
                self.place_lines(&lines[idx..], content_x, content_width, inline_tag);
                break;
            }

            // Need to split or push to the next page, honoring `orphans` and `widows`.
            let take = if fit_count < orphans {
                if self.page_has_content {
                    self.new_page()?;
                    continue;
                }
                // Empty page: guarantee monotonic progress even for oversized lines.
                fit_count.max(1)
            } else {
                let leftover = remaining_lines - fit_count;
                if leftover < widows {
                    let adjusted = remaining_lines.saturating_sub(widows);
                    if adjusted >= orphans && adjusted > 0 {
                        adjusted
                    } else if self.page_has_content {
                        self.new_page()?;
                        continue;
                    } else {
                        fit_count.max(1)
                    }
                } else {
                    fit_count
                }
            };

            if !recorded_meta {
                let (_, origin_y) = self.content_origin();
                let top_y = Pt(origin_y.raw() + self.cursor_y.raw());
                for id in anchors {
                    self.record_anchor(id, content_x, top_y);
                }
                let at_start = !self.page_has_content;
                for (name, val) in string_sets {
                    self.tracking.record_string_set(
                        self.current_page_idx,
                        name.clone(),
                        val.clone(),
                        at_start,
                    );
                }
                recorded_meta = true;
            }

            self.place_lines(
                &lines[idx..idx + take],
                content_x,
                content_width,
                inline_tag,
            );
            idx += take;
            if idx < lines.len() {
                self.new_page()?;
            }
        }

        Ok(())
    }

    fn place_lines(
        &mut self,
        lines: &[ShapedLine],
        content_x: Pt,
        content_width: Pt,
        tag: FragmentTag,
    ) {
        let (_, origin_y) = self.content_origin();
        for line in lines {
            let line_y = Pt(origin_y.raw() + self.cursor_y.raw());
            self.current_page_mut().fragments.push(Fragment {
                rect: Rect {
                    x: content_x,
                    y: line_y,
                    width: content_width,
                    height: line.height,
                },
                kind: FragmentKind::TextLine {
                    runs: line.runs.clone(),
                    baseline: line.baseline,
                },
                tag,
            });
            self.cursor_y = Pt(self.cursor_y.raw() + line.height.raw());
            self.page_has_content = true;
        }
    }

    /// Measures the full unsplit height of a block (for `break-inside: avoid` and `break-after: avoid`).
    fn measure_block_height(&mut self, block: &BlockNode, container_width: Pt) -> f32 {
        let style = &block.style;
        let bw = style.borders.widths();
        let content_width = Pt((container_width.raw()
            - style.margin.horizontal().raw()
            - bw.horizontal().raw()
            - style.padding.horizontal().raw())
        .max(1.0));

        let mut total = bw.vertical().raw() + style.padding.vertical().raw();
        if block.is_hr {
            return total + 1.0;
        }

        let mut prev_margin = Pt::ZERO;
        let mut first = true;
        for child in &block.children {
            match child {
                BlockChild::Block(cb) => {
                    if !first {
                        total += collapse_margins(prev_margin, cb.style.margin.top).raw();
                    }
                    total += self.measure_block_height(cb, content_width);
                    prev_margin = cb.style.margin.bottom;
                    first = false;
                }
                BlockChild::FlexGrid(fg) => {
                    if !first {
                        total += collapse_margins(prev_margin, fg.style.margin.top).raw();
                    }
                    total += measure_flex_grid_height(
                        fg,
                        content_width,
                        self.font_cx,
                        &mut self.layout_cx,
                    );
                    prev_margin = fg.style.margin.bottom;
                    first = false;
                }
                BlockChild::Table(tb) => {
                    if !first {
                        total += collapse_margins(prev_margin, tb.style.margin.top).raw();
                    }
                    total +=
                        measure_table_height(tb, content_width, self.font_cx, &mut self.layout_cx);
                    prev_margin = tb.style.margin.bottom;
                    first = false;
                }
                BlockChild::Replaced(rep) => {
                    if !first {
                        total += collapse_margins(prev_margin, rep.style.margin.top).raw();
                    }
                    total += measure_replaced_height(rep, content_width);
                    prev_margin = rep.style.margin.bottom;
                    first = false;
                }
                BlockChild::Inline { items, style, .. } => {
                    if !first {
                        total += prev_margin.raw();
                    }
                    let lines = shape_inline_items(
                        items,
                        style,
                        content_width,
                        self.font_cx,
                        &mut self.layout_cx,
                    );
                    total += lines.iter().map(|l| l.height.raw()).sum::<f32>();
                    prev_margin = Pt::ZERO;
                    first = false;
                }
                BlockChild::RunningElement { .. } => {}
            }
        }
        let v_chrome = bw.vertical().raw() + style.padding.vertical().raw();
        resolve_block_target_height(style, total, v_chrome)
    }

    /// Measures the minimum height needed to start this block without creating an empty sliver
    /// or violating `orphans` on its first inline paragraph.
    fn measure_min_start_height(&mut self, block: &BlockNode, container_width: Pt) -> f32 {
        let style = &block.style;
        let bw = style.borders.widths();
        let top_chrome = bw.top.raw() + style.padding.top.raw();
        if block.is_hr {
            return top_chrome + bw.bottom.raw() + style.padding.bottom.raw() + 1.0;
        }

        let content_width = Pt((container_width.raw()
            - style.margin.horizontal().raw()
            - bw.horizontal().raw()
            - style.padding.horizontal().raw())
        .max(1.0));

        let first_child_h = match block
            .children
            .iter()
            .find(|c| !matches!(c, BlockChild::RunningElement { .. }))
        {
            Some(BlockChild::Inline { items, style, .. }) => {
                self.measure_inline_min_height(items, style, content_width)
            }
            Some(BlockChild::Block(cb)) => self.measure_min_start_height(cb, content_width),
            Some(BlockChild::FlexGrid(fg)) => measure_flex_grid_min_start_height(
                fg,
                content_width,
                self.font_cx,
                &mut self.layout_cx,
            ),
            Some(BlockChild::Table(tb)) => {
                measure_table_min_start_height(tb, content_width, self.font_cx, &mut self.layout_cx)
            }
            Some(BlockChild::Replaced(rep)) => measure_replaced_height(rep, content_width),
            Some(BlockChild::RunningElement { .. }) | None => {
                bw.bottom.raw() + style.padding.bottom.raw()
            }
        };

        top_chrome + first_child_h
    }

    fn measure_inline_min_height(
        &mut self,
        items: &[InlineItem],
        style: &ComputedStyle,
        content_width: Pt,
    ) -> f32 {
        let lines = shape_inline_items(
            items,
            style,
            content_width,
            self.font_cx,
            &mut self.layout_cx,
        );
        if lines.is_empty() {
            return 0.0;
        }
        let orphans = usize::from(style.orphans.max(1)).min(lines.len());
        lines[..orphans].iter().map(|l| l.height.raw()).sum()
    }
}

/// Executes full fragmentation-first layout on a parsed DOM and resolved [`StyleTree`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn layout_tree(
    doc: &Document,
    style_tree: &StyleTree,
    font_cx: &mut ParleyFontContext,
    worker_sync: WorkerFontSync,
    max_pages: usize,
    max_nesting_depth: usize,
    base_dir: Option<&Path>,
    enable_tagging: bool,
) -> Result<(LayoutDocument, LayoutTimings), LayoutError> {
    let total_start = Stopwatch::start();
    if doc.max_depth() > max_nesting_depth {
        return Err(LayoutError::NestingDepthExceeded {
            limit: max_nesting_depth,
        });
    }
    let metadata = extract_document_metadata(doc);
    let title = metadata.title.clone();

    let (struct_tree, tag_map) = if enable_tagging {
        build_struct_tree(doc, style_tree, metadata.language.as_deref())
    } else {
        (StructTree::default(), DomTagMap::disabled())
    };

    let t_block_tree = Stopwatch::start();
    let root = build_block_tree(doc, style_tree, base_dir, &tag_map);
    let block_tree_us = t_block_tree.elapsed_us();

    let mut paginator = Paginator::new(style_tree, max_pages, font_cx, worker_sync)?;
    paginator.timings.block_tree_us = block_tree_us;

    let t_paginate = Stopwatch::start();
    let (origin_x, _) = paginator.content_origin();
    let content_w = paginator.current_page().style.content_width();
    paginator.layout_block(&root, origin_x, content_w, true)?;
    let paginate_total_us = t_paginate.elapsed_us();
    let table_total_us = paginator.timings.table_sizing_us
        + paginator.timings.table_cell_layout_us
        + paginator.timings.table_emit_us;
    paginator.timings.paginate_other_us = paginate_total_us.saturating_sub(table_total_us);

    // Phase 2: render all 16 `@page` margin boxes with exact `counter(pages)`,
    // `string-set`, and `running()` state, then extract & resolve PDF link annotations.
    let t_margin = Stopwatch::start();
    render_all_page_margin_boxes(
        &mut paginator.pages,
        style_tree,
        &paginator.tracking,
        paginator.font_cx,
        &paginator.worker_sync,
        &mut paginator.layout_cx,
    );
    paginator.timings.margin_boxes_us = t_margin.elapsed_us();

    let t_links = Stopwatch::start();
    extract_page_links_and_resolve(
        &mut paginator.pages,
        &paginator.explicit_links,
        &paginator.anchor_map,
        &struct_tree,
    );
    paginator.timings.links_us = t_links.elapsed_us();
    paginator.timings.total_us = total_start.elapsed_us();

    let timings = paginator.timings;
    Ok((
        LayoutDocument {
            pages: paginator.pages,
            bookmarks: paginator.bookmarks,
            anchors: paginator.anchors,
            title,
            metadata,
            struct_tree,
            custom_fonts: Vec::new(),
        },
        timings,
    ))
}

/// Platform-portable microsecond stopwatch (no-op on `wasm32-unknown-unknown` where
/// `std::time::Instant::now()` is unsupported).
#[derive(Clone, Copy)]
pub(crate) struct Stopwatch {
    #[cfg(not(target_arch = "wasm32"))]
    start: std::time::Instant,
}

impl Stopwatch {
    #[inline]
    pub(crate) fn start() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            start: std::time::Instant::now(),
        }
    }

    #[inline]
    pub(crate) fn elapsed_us(self) -> u64 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            u64::try_from(self.start.elapsed().as_micros()).unwrap_or(u64::MAX)
        }
        #[cfg(target_arch = "wasm32")]
        {
            0
        }
    }
}

/// Computes outer `(min_content, max_content)` widths of a replaced element (`<img>` / `<svg>`).
#[must_use]
pub(crate) fn measure_replaced_intrinsic_widths(replaced: &ReplacedNode) -> (f32, f32) {
    let style = &replaced.style;
    let bw = style.borders.widths();
    let chrome =
        style.margin.horizontal().raw() + bw.horizontal().raw() + style.padding.horizontal().raw();
    let w = match &style.width {
        SizeValue::Length(pt) => match style.box_sizing {
            BoxSizing::BorderBox => pt.raw().max(0.0) + style.margin.horizontal().raw(),
            BoxSizing::ContentBox => pt.raw().max(0.0) + chrome,
        },
        SizeValue::Calc(expr) if expr.is_percent_free() => {
            let pt = expr.evaluate(Pt::ZERO);
            match style.box_sizing {
                BoxSizing::BorderBox => pt.raw().max(0.0) + style.margin.horizontal().raw(),
                BoxSizing::ContentBox => pt.raw().max(0.0) + chrome,
            }
        }
        SizeValue::Auto | SizeValue::Percent(_) | SizeValue::Calc(_) => {
            let nat = replaced
                .attr_width
                .unwrap_or(replaced.natural_width)
                .raw()
                .max(1.0);
            nat + chrome
        }
    };
    (w, w)
}

/// Computes outer border-box height of a replaced element at `container_width`.
#[must_use]
pub(crate) fn measure_replaced_height(replaced: &ReplacedNode, container_width: Pt) -> f32 {
    let style = &replaced.style;
    let bw = style.borders.widths();
    let avail_w = Pt((container_width.raw() - style.margin.horizontal().raw()).max(1.0));
    let (_, content_h) = resolve_replaced_content_size(replaced, avail_w, None);
    content_h.raw() + bw.vertical().raw() + style.padding.vertical().raw()
}

/// Lays out a replaced element (`<img>` / `<svg>`) unpaginated at `(container_x, 0)`,
/// returning `(border_box_height, fragments)`.
#[must_use]
pub(crate) fn layout_replaced_unpaginated(
    replaced: &ReplacedNode,
    container_x: Pt,
    container_width: Pt,
) -> (f32, Vec<Fragment>) {
    let style = &replaced.style;
    let bw = style.borders.widths();
    let avail_w = Pt((container_width.raw() - style.margin.horizontal().raw()).max(1.0));
    let (content_w, content_h) = resolve_replaced_content_size(replaced, avail_w, None);
    let border_box_w =
        Pt(content_w.raw() + bw.horizontal().raw() + style.padding.horizontal().raw());
    let border_box_h = content_h.raw() + bw.vertical().raw() + style.padding.vertical().raw();

    let border_box_x = if style.margin_left_auto && style.margin_right_auto {
        Pt(container_x.raw() + ((container_width.raw() - border_box_w.raw()).max(0.0)) * 0.5)
    } else if style.margin_left_auto {
        let right_edge = container_x.raw() + container_width.raw() - style.margin.right.raw();
        Pt((right_edge - border_box_w.raw()).max(container_x.raw()))
    } else {
        Pt(container_x.raw() + style.margin.left.raw())
    };

    let border_box_rect = Rect {
        x: border_box_x,
        y: Pt::ZERO,
        width: border_box_w,
        height: Pt(border_box_h),
    };

    let has_transform = !style.transform.is_empty();
    let has_opacity = style.opacity < 1.0;

    let mut out = Vec::with_capacity(6);
    if has_transform {
        let mat = compute_transform_matrix(
            &style.transform,
            style.transform_origin,
            border_box_rect.x.raw(),
            border_box_rect.y.raw(),
            border_box_rect.width.raw(),
            border_box_rect.height.raw(),
        );
        if !is_identity_affine(mat) {
            out.push(Fragment {
                rect: border_box_rect,
                kind: FragmentKind::PushTransform(mat),
                tag: FragmentTag::None,
            });
        }
    }
    let pushed_transform = !out.is_empty();

    if has_opacity {
        out.push(Fragment {
            rect: border_box_rect,
            kind: FragmentKind::PushOpacity(style.opacity.clamp(0.0, 1.0)),
            tag: FragmentTag::None,
        });
    }

    if style.visibility == Visibility::Visible {
        if has_visible_box(style, &replaced.background_layers) {
            out.push(Fragment {
                rect: border_box_rect,
                kind: FragmentKind::Box {
                    background: style.background_color,
                    background_layers: replaced.background_layers.clone(),
                    borders: style.borders,
                    border_radius: style.border_radius,
                    box_shadows: style.box_shadows.clone(),
                },
                tag: FragmentTag::Artifact(ArtifactKind::Layout),
            });
        }

        let content_rect = Rect {
            x: Pt(border_box_x.raw() + bw.left.raw() + style.padding.left.raw()),
            y: Pt(bw.top.raw() + style.padding.top.raw()),
            width: content_w,
            height: content_h,
        };
        let (draw_rect, clip_rect) = compute_object_fit(
            content_rect,
            replaced.natural_width,
            replaced.natural_height,
            replaced.style.object_fit,
        );
        out.push(Fragment {
            rect: draw_rect,
            kind: FragmentKind::Image {
                source: replaced.source.clone(),
                clip_rect,
            },
            tag: replaced.tag,
        });
    }

    if has_opacity {
        out.push(Fragment {
            rect: Rect::default(),
            kind: FragmentKind::PopOpacity,
            tag: FragmentTag::None,
        });
    }
    if pushed_transform {
        out.push(Fragment {
            rect: Rect::default(),
            kind: FragmentKind::PopTransform,
            tag: FragmentTag::None,
        });
    }

    (border_box_h, out)
}

/// Resolves a block's final border-box height honoring explicit `height`, `min-height`, and `max-height`.
#[must_use]
pub(crate) fn resolve_block_target_height(
    style: &ComputedStyle,
    natural_border_box_h: f32,
    v_chrome: f32,
) -> f32 {
    let resolve_abs_h = |sz: &SizeValue| -> Option<f32> {
        let raw = match sz {
            SizeValue::Length(pt) => Some(pt.raw().max(0.0)),
            SizeValue::Calc(expr) if expr.is_percent_free() => {
                Some(expr.evaluate(Pt::ZERO).raw().max(0.0))
            }
            SizeValue::Auto | SizeValue::Percent(_) | SizeValue::Calc(_) => None,
        }?;
        Some(match style.box_sizing {
            BoxSizing::BorderBox => raw.max(v_chrome),
            BoxSizing::ContentBox => raw + v_chrome,
        })
    };

    let mut h = resolve_abs_h(&style.height).unwrap_or(natural_border_box_h);
    if let Some(min_h) = resolve_abs_h(&style.min_height) {
        h = h.max(min_h);
    }
    if let Some(max_h) = resolve_abs_h(&style.max_height) {
        h = h.min(max_h);
    }
    h.max(0.0)
}

/// Returns `true` if a box needs an [`ActiveBox`] wrapper (chrome, clip, opacity, or transform).
#[must_use]
pub(crate) fn has_active_layer(
    style: &ComputedStyle,
    background_layers: &[ResolvedBackgroundLayer],
) -> bool {
    (style.visibility == Visibility::Visible && has_visible_box(style, background_layers))
        || style.overflow_x.clips()
        || style.overflow_y.clips()
        || style.opacity < 1.0
        || !style.transform.is_empty()
}

pub(crate) fn has_visible_box(
    style: &ComputedStyle,
    background_layers: &[ResolvedBackgroundLayer],
) -> bool {
    if style.background_color.a > 0
        || !background_layers.is_empty()
        || !style.box_shadows.is_empty()
    {
        return true;
    }
    let sides = [
        style.borders.top,
        style.borders.right,
        style.borders.bottom,
        style.borders.left,
    ];
    sides.iter().any(|s| {
        !matches!(s.style, BorderStyle::None | BorderStyle::Hidden)
            && s.width.raw() > 0.0
            && s.color.a > 0
    })
}

/// Wraps a fragment slice for an unpaginated box (in tables/flex/grid) with transform, opacity,
/// box chrome, and overflow clipping.
pub(crate) fn wrap_unpaginated_box(
    box_rect: Rect,
    style: &ComputedStyle,
    background_layers: &[ResolvedBackgroundLayer],
    inner_fragments: Vec<Fragment>,
    out: &mut Vec<Fragment>,
) {
    let pushed_transform = if style.transform.is_empty() {
        false
    } else {
        let mat = compute_transform_matrix(
            &style.transform,
            style.transform_origin,
            box_rect.x.raw(),
            box_rect.y.raw(),
            box_rect.width.raw(),
            box_rect.height.raw(),
        );
        if is_identity_affine(mat) {
            false
        } else {
            out.push(Fragment {
                rect: box_rect,
                kind: FragmentKind::PushTransform(mat),
                tag: FragmentTag::None,
            });
            true
        }
    };

    let pushed_opacity = if style.opacity < 1.0 {
        out.push(Fragment {
            rect: box_rect,
            kind: FragmentKind::PushOpacity(style.opacity.clamp(0.0, 1.0)),
            tag: FragmentTag::None,
        });
        true
    } else {
        false
    };

    if style.visibility == Visibility::Visible && has_visible_box(style, background_layers) {
        out.push(Fragment {
            rect: box_rect,
            kind: FragmentKind::Box {
                background: style.background_color,
                background_layers: background_layers.to_vec(),
                borders: style.borders,
                border_radius: style.border_radius,
                box_shadows: style.box_shadows.clone(),
            },
            tag: FragmentTag::Artifact(ArtifactKind::Layout),
        });
    }

    let pushed_clip = if style.overflow_x.clips() || style.overflow_y.clips() {
        let (clip_rect, clip_radii) =
            inner_padding_clip(box_rect, style.borders, style.border_radius);
        out.push(Fragment {
            rect: clip_rect,
            kind: FragmentKind::PushClip { radii: clip_radii },
            tag: FragmentTag::None,
        });
        true
    } else {
        false
    };

    out.extend(inner_fragments);

    if pushed_clip {
        out.push(Fragment {
            rect: Rect::default(),
            kind: FragmentKind::PopClip,
            tag: FragmentTag::None,
        });
    }
    if pushed_opacity {
        out.push(Fragment {
            rect: Rect::default(),
            kind: FragmentKind::PopOpacity,
            tag: FragmentTag::None,
        });
    }
    if pushed_transform {
        out.push(Fragment {
            rect: Rect::default(),
            kind: FragmentKind::PopTransform,
            tag: FragmentTag::None,
        });
    }
}

pub(crate) fn collapse_margins(a: Pt, b: Pt) -> Pt {
    if a.raw() >= 0.0 && b.raw() >= 0.0 {
        Pt(a.raw().max(b.raw()))
    } else if a.raw() < 0.0 && b.raw() < 0.0 {
        Pt(a.raw().min(b.raw()))
    } else {
        Pt(a.raw() + b.raw())
    }
}

fn count_fitting_lines(lines: &[ShapedLine], remaining_h: f32) -> usize {
    let mut used = 0.0_f32;
    let mut count = 0;
    for line in lines {
        // Small floating-point epsilon avoids spurious breaks on exact page-height matches.
        if used + line.height.raw() <= remaining_h + 0.05 {
            used += line.height.raw();
            count += 1;
        } else {
            break;
        }
    }
    count
}
