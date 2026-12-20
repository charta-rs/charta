//! Block formatting context (BFC), box model, margin collapsing, and
//! fragmentation-first line-level pagination with `orphans`/`widows` and `break-*`.

use std::collections::HashMap;
use std::path::Path;

use charta_css::{
    BookmarkLevel, BookmarkState, BorderSide, BorderStyle, Borders, BoxSizing, BreakRule, Color,
    ComputedStyle, CornerRadii, Display, PageStyle, Position, Pt, SizeValue, StyleTree,
};
use charta_dom::{Document, NodeData, NodeId};
use parley::{FontContext as ParleyFontContext, LayoutContext};

use crate::accessibility::{DomTagMap, build_struct_tree, extract_document_metadata};
use crate::inline::{InlineItem, TextBrush, shape_inline_items};
use crate::media::{
    ReplacedNode, build_img_node, build_svg_node, compute_object_fit, resolve_replaced_content_size,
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
    ArtifactKind, BookmarkItem, Fragment, FragmentKind, FragmentTag, LayoutDocument, LayoutError,
    LayoutTimings, NamedAnchor, PageFragment, Rect, ShapedLine, StructNodeId, StructTree,
    WorkerFontSync,
};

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
    let mut children = Vec::new();
    let mut pending_inlines = Vec::new();
    let mut pending_anchors = Vec::new();
    let mut pending_string_sets = Vec::new();

    for child_id in doc.children(start) {
        collect_node(
            doc,
            style_tree,
            child_id,
            &root_style,
            root_tag,
            false,
            base_dir,
            None,
            tag_map,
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
        is_hr: false,
        string_sets: Vec::new(),
        bookmark: None,
        children,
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
    base_dir: Option<&Path>,
    active_href: Option<&str>,
    tag_map: &DomTagMap,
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
                let mut block = build_block_element(
                    doc,
                    style_tree,
                    node_id,
                    preserve_ws || el.tag.eq_ignore_ascii_case("pre"),
                    base_dir,
                    active_href,
                    tag_map,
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

            let child_preserve = preserve_ws || el.tag.eq_ignore_ascii_case("pre");

            if style.display == Display::Inline {
                if let Some(id) = el.id() {
                    pending_anchors.push(id.to_owned());
                }
                if !style.string_set.is_empty() {
                    pending_string_sets.extend(evaluate_string_sets(doc, node_id, style));
                }
                collect_inline_subtree(
                    doc,
                    style_tree,
                    node_id,
                    container_tag,
                    child_preserve,
                    base_dir,
                    next_href,
                    tag_map,
                    pending_inlines,
                    pending_anchors,
                    pending_string_sets,
                    out_children,
                );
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
                let block = build_block_element(
                    doc,
                    style_tree,
                    node_id,
                    child_preserve,
                    base_dir,
                    next_href,
                    tag_map,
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
                    preserve_whitespace: preserve_ws,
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
                    base_dir,
                    active_href,
                    tag_map,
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
    base_dir: Option<&Path>,
    active_href: Option<&str>,
    tag_map: &DomTagMap,
    pending_inlines: &mut Vec<InlineItem>,
    pending_anchors: &mut Vec<String>,
    pending_string_sets: &mut Vec<(String, String)>,
    out_children: &mut Vec<BlockChild>,
) {
    let elem_style = style_tree.get(elem_id);
    for child_id in doc.children(elem_id) {
        collect_node(
            doc,
            style_tree,
            child_id,
            elem_style,
            container_tag,
            preserve_ws,
            base_dir,
            active_href,
            tag_map,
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
    let style = style_tree.get(elem_id).clone();
    let elem_tag = tag_map.tag_for(elem_id);
    let el = doc.element(elem_id);
    let next_href = if el.is_some_and(|e| e.tag.eq_ignore_ascii_case("a")) {
        el.and_then(|e| e.attr("href")).or(active_href)
    } else {
        active_href
    };
    let mut children = Vec::new();
    let mut pending_inlines = Vec::new();
    let mut pending_anchors = Vec::new();
    let mut pending_string_sets = Vec::new();

    if style.display == Display::ListItem {
        pending_inlines.push(InlineItem::Text {
            text: String::from("\u{2022} "),
            style: style.clone(),
            preserve_whitespace: true,
            link_href: None,
            struct_node: tag_map.list_label_for(elem_id),
            link_struct_node: None,
        });
    }

    for child_id in doc.children(elem_id) {
        collect_node(
            doc,
            style_tree,
            child_id,
            &style,
            elem_tag,
            preserve_ws,
            base_dir,
            next_href,
            tag_map,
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

    let string_sets = evaluate_string_sets(doc, elem_id, &style);
    let bookmark = build_pending_bookmark(doc, elem_id, &style);

    BlockNode {
        id: el.and_then(|e| e.id()).map(ToString::to_string),
        tag: elem_tag,
        style,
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
            ..
        } => *preserve_whitespace || !text.trim().is_empty(),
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

/// Active container box being sliced across one or more pages.
pub(crate) struct ActiveBox {
    x: Pt,
    width: Pt,
    background: Color,
    borders: Borders,
    border_radius: CornerRadii,
    slice_start_y: Pt,
    fragment_index: usize,
    is_continuation: bool,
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
    pub(crate) fn restore_boxes_after_band(
        &mut self,
        mut saved_boxes: Vec<ActiveBox>,
        start_page: usize,
        end_page: usize,
    ) {
        if end_page > start_page {
            let start_origin_y = self.pages[start_page].style.margin.top;
            let start_content_h = self.pages[start_page].style.content_height();
            for active in &saved_boxes {
                let slice_height =
                    Pt((start_content_h.raw() - active.slice_start_y.raw()).max(0.0));
                let borders = Borders {
                    top: if active.is_continuation {
                        BorderSide::default()
                    } else {
                        active.borders.top
                    },
                    right: active.borders.right,
                    bottom: BorderSide::default(),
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
                    bottom_right: Pt::ZERO,
                    bottom_left: Pt::ZERO,
                };
                self.pages[start_page].fragments[active.fragment_index] = Fragment {
                    rect: Rect {
                        x: active.x,
                        y: Pt(start_origin_y.raw() + active.slice_start_y.raw()),
                        width: active.width,
                        height: slice_height,
                    },
                    kind: FragmentKind::Box {
                        background: active.background,
                        borders,
                        border_radius: radii,
                    },
                    tag: FragmentTag::Artifact(ArtifactKind::Layout),
                };
            }

            for page in &mut self.pages[(start_page + 1)..end_page] {
                let mid_origin_y = page.style.margin.top;
                let mid_h = page.style.content_height();
                for (insert_idx, active) in saved_boxes.iter().enumerate() {
                    let borders = Borders {
                        top: BorderSide::default(),
                        right: active.borders.right,
                        bottom: BorderSide::default(),
                        left: active.borders.left,
                    };
                    page.fragments.insert(
                        insert_idx,
                        Fragment {
                            rect: Rect {
                                x: active.x,
                                y: mid_origin_y,
                                width: active.width,
                                height: mid_h,
                            },
                            kind: FragmentKind::Box {
                                background: active.background,
                                borders,
                                border_radius: CornerRadii::default(),
                            },
                            tag: FragmentTag::Artifact(ArtifactKind::Layout),
                        },
                    );
                }
            }

            let end_origin_y = self.pages[end_page].style.margin.top;
            for (insert_idx, active) in saved_boxes.iter_mut().enumerate() {
                self.pages[end_page].fragments.insert(
                    insert_idx,
                    Fragment {
                        rect: Rect {
                            x: active.x,
                            y: end_origin_y,
                            width: active.width,
                            height: Pt::ZERO,
                        },
                        kind: FragmentKind::Box {
                            background: active.background,
                            borders: Borders::default(),
                            border_radius: CornerRadii::default(),
                        },
                        tag: FragmentTag::Artifact(ArtifactKind::Layout),
                    },
                );
                active.fragment_index = insert_idx;
                active.slice_start_y = Pt::ZERO;
                active.is_continuation = true;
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
        // Finalize open box slices on the outgoing page (bottom borders omitted on split).
        let outgoing_origin_y = self.current_page().style.margin.top;
        let outgoing_cursor = self.cursor_y;
        let page_idx = self.current_page_idx;
        for active in &self.active_boxes {
            let slice_height = Pt((outgoing_cursor.raw() - active.slice_start_y.raw()).max(0.0));
            let borders = Borders {
                top: if active.is_continuation {
                    BorderSide::default()
                } else {
                    active.borders.top
                },
                right: active.borders.right,
                bottom: BorderSide::default(),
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
                bottom_right: Pt::ZERO,
                bottom_left: Pt::ZERO,
            };
            self.pages[page_idx].fragments[active.fragment_index] = Fragment {
                rect: Rect {
                    x: active.x,
                    y: Pt(outgoing_origin_y.raw() + active.slice_start_y.raw()),
                    width: active.width,
                    height: slice_height,
                },
                kind: FragmentKind::Box {
                    background: active.background,
                    borders,
                    border_radius: radii,
                },
                tag: FragmentTag::Artifact(ArtifactKind::Layout),
            };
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

        // Open continuation slices for every enclosing container box on the new page.
        let new_origin_y = self.pages[self.current_page_idx].style.margin.top;
        let new_page_idx = self.current_page_idx;
        for active in &mut self.active_boxes {
            let frag_idx = self.pages[new_page_idx].fragments.len();
            self.pages[new_page_idx].fragments.push(Fragment {
                rect: Rect {
                    x: active.x,
                    y: new_origin_y,
                    width: active.width,
                    height: Pt::ZERO,
                },
                kind: FragmentKind::Box {
                    background: active.background,
                    borders: Borders::default(),
                    border_radius: CornerRadii::default(),
                },
                tag: FragmentTag::Artifact(ArtifactKind::Layout),
            });
            active.fragment_index = frag_idx;
            active.slice_start_y = Pt::ZERO;
            active.is_continuation = true;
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

        let has_box_chrome = has_visible_box(style);
        let top_chrome = border_widths.top.raw() + style.padding.top.raw();
        let bottom_chrome = border_widths.bottom.raw() + style.padding.bottom.raw();

        if has_box_chrome {
            self.open_box_slice(border_box_x, border_box_width, style);
        }

        if top_chrome > 0.0 {
            self.cursor_y = Pt(self.cursor_y.raw() + top_chrome);
            self.pending_margin_bottom = Pt::ZERO;
            self.page_has_content = true;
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

        if has_box_chrome {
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

    pub(crate) fn open_box_slice(&mut self, x: Pt, width: Pt, style: &ComputedStyle) {
        let origin_y = self.current_page().style.margin.top;
        let slice_start_y = self.cursor_y;
        let frag_idx = self.current_page().fragments.len();
        self.current_page_mut().fragments.push(Fragment {
            rect: Rect {
                x,
                y: Pt(origin_y.raw() + slice_start_y.raw()),
                width,
                height: Pt::ZERO,
            },
            kind: FragmentKind::Box {
                background: style.background_color,
                borders: Borders::default(),
                border_radius: CornerRadii::default(),
            },
            tag: FragmentTag::Artifact(ArtifactKind::Layout),
        });
        self.active_boxes.push(ActiveBox {
            x,
            width,
            background: style.background_color,
            borders: style.borders,
            border_radius: style.border_radius,
            slice_start_y,
            fragment_index: frag_idx,
            is_continuation: false,
        });
    }

    pub(crate) fn close_box_slice(&mut self) {
        if let Some(active) = self.active_boxes.pop() {
            let origin_y = self.current_page().style.margin.top;
            let slice_height = Pt((self.cursor_y.raw() - active.slice_start_y.raw()).max(0.0));
            let borders = Borders {
                top: if active.is_continuation {
                    BorderSide::default()
                } else {
                    active.borders.top
                },
                right: active.borders.right,
                bottom: active.borders.bottom,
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
                bottom_right: active.border_radius.bottom_right,
                bottom_left: active.border_radius.bottom_left,
            };
            self.current_page_mut().fragments[active.fragment_index] = Fragment {
                rect: Rect {
                    x: active.x,
                    y: Pt(origin_y.raw() + active.slice_start_y.raw()),
                    width: active.width,
                    height: slice_height,
                },
                kind: FragmentKind::Box {
                    background: active.background,
                    borders,
                    border_radius: radii,
                },
                tag: FragmentTag::Artifact(ArtifactKind::Layout),
            };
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
            && let Some(first_frag) = frags.first()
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
                }
                BlockChild::FlexGrid(fg_node) => {
                    layout_flex_grid_paginated(self, fg_node, cur_x, cur_w)?;
                }
                BlockChild::Table(table_node) => {
                    layout_table_paginated(self, table_node, cur_x, cur_w)?;
                }
                BlockChild::Replaced(replaced_node) => {
                    self.layout_replaced(replaced_node, cur_x, cur_w)?;
                }
                BlockChild::Inline {
                    items,
                    style,
                    tag,
                    anchors,
                    string_sets,
                } => {
                    self.layout_inline_block(
                        items,
                        style,
                        *tag,
                        anchors,
                        string_sets,
                        cur_x,
                        cur_w,
                    )?;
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
        inline_tag: FragmentTag,
        anchors: &[String],
        string_sets: &[(String, String)],
        content_x: Pt,
        content_width: Pt,
    ) -> Result<(), LayoutError> {
        let lines = shape_inline_items(
            items,
            style,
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
        total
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

    let mut out = Vec::with_capacity(2);
    if has_visible_box(style) {
        out.push(Fragment {
            rect: Rect {
                x: border_box_x,
                y: Pt::ZERO,
                width: border_box_w,
                height: Pt(border_box_h),
            },
            kind: FragmentKind::Box {
                background: style.background_color,
                borders: style.borders,
                border_radius: style.border_radius,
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

    (border_box_h, out)
}

pub(crate) fn has_visible_box(style: &ComputedStyle) -> bool {
    if style.background_color.a > 0 {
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
