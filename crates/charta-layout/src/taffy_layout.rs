//! CSS Flexbox & CSS Grid layout engine backed by `taffy` with fragmentation-first pagination.
//!
//! Translates Charta's [`ComputedStyle`] into `taffy::Style`, measures leaf items
//! (blocks, inline text via `parley`, nested tables, and replaced `<img>`/`<svg>`
//! elements) using `compute_layout_with_measure`, and paginates multi-row / multi-column
//! flex and grid containers cleanly across page breaks.

use std::path::Path;

use charta_css::{
    AlignContent as CssAlignContent, AlignItems as CssAlignItems, AlignSelf as CssAlignSelf,
    BoxSizing as CssBoxSizing, BreakRule, ComputedStyle, CornerRadii, Display as CssDisplay,
    FlexDirection as CssFlexDirection, FlexWrap as CssFlexWrap, GridAutoFlow as CssGridAutoFlow,
    GridLinePlacement as CssGridLinePlacement, GridRepeatCount as CssGridRepeatCount,
    GridTrackBreadth as CssGridTrackBreadth, GridTrackEntry as CssGridTrackEntry,
    GridTrackSize as CssGridTrackSize, JustifyContent as CssJustifyContent,
    JustifyItems as CssJustifyItems, JustifySelf as CssJustifySelf, Pt, SizeValue, StyleTree,
    Visibility,
};
use charta_dom::{Document, NodeData, NodeId};
use parley::{FontContext as ParleyFontContext, LayoutContext};
use taffy::prelude as tf;
use taffy::style_helpers::{TaffyAuto, TaffyGridLine, TaffyMaxContent, TaffyMinContent};
use taffy::{
    AvailableSpace, Dimension, GridPlacement, GridTemplateComponent, GridTemplateRepetition,
    LengthPercentage, LengthPercentageAuto, Line, MaxTrackSizingFunction, MinTrackSizingFunction,
    NodeId as TaffyNodeId, RepetitionCount, Size, Style as TaffyStyle, TaffyTree,
    TrackSizingFunction,
};

use crate::accessibility::DomTagMap;
use crate::block::{
    BlockChild, BlockNode, CounterEnv, Paginator, build_block_element, build_pseudo_block,
    has_active_layer, has_visible_box, layout_replaced_unpaginated,
    measure_replaced_intrinsic_widths, wrap_unpaginated_box,
};
use crate::inline::{ActiveDecorations, InlineItem, TextBrush};
use crate::media::{
    ReplacedNode, build_img_node, build_svg_node, resolve_background_layers,
    resolve_replaced_content_size,
};
use crate::table::{
    TableNode, build_table_node, layout_table_paginated, layout_unpaginated_children,
    layout_unpaginated_table, measure_block_intrinsic_widths, measure_table_intrinsic_widths,
    translate_fragments,
};
use crate::{Fragment, FragmentKind, FragmentTag, LayoutError, Rect, ResolvedBackgroundLayer};

/// A CSS Flexbox or CSS Grid container node ready for `taffy` layout & fragmentation.
#[derive(Debug, Clone)]
pub(crate) struct FlexGridNode {
    pub id: Option<String>,
    pub style: ComputedStyle,
    pub background_layers: Vec<ResolvedBackgroundLayer>,
    pub children: Vec<FlexGridItem>,
}

/// A direct child item inside a [`FlexGridNode`] (CSS blockified item).
#[derive(Debug, Clone)]
pub(crate) enum FlexGridItem {
    FlexGrid(Box<FlexGridNode>),
    Block(BlockNode),
    Table(TableNode),
    Replaced(ReplacedNode),
}

impl FlexGridItem {
    fn style(&self) -> &ComputedStyle {
        match self {
            Self::FlexGrid(fg) => &fg.style,
            Self::Block(b) => &b.style,
            Self::Table(t) => &t.style,
            Self::Replaced(r) => &r.style,
        }
    }
}

/// Returns `true` if `display` establishes a Flexbox or CSS Grid formatting context.
#[must_use]
pub(crate) const fn is_flex_or_grid(display: CssDisplay) -> bool {
    matches!(
        display,
        CssDisplay::Flex | CssDisplay::InlineFlex | CssDisplay::Grid | CssDisplay::InlineGrid
    )
}

/// Builds a [`FlexGridNode`] from a DOM element with `display: flex | inline-flex | grid | inline-grid`.
#[allow(clippy::too_many_lines)]
pub(crate) fn build_flex_grid_node(
    doc: &Document,
    style_tree: &StyleTree,
    elem_id: NodeId,
    preserve_ws: bool,
    base_dir: Option<&Path>,
    active_href: Option<&str>,
    tag_map: &DomTagMap,
) -> FlexGridNode {
    let style = style_tree.get(elem_id).clone();
    let background_layers = resolve_background_layers(&style, base_dir);
    let container_tag = tag_map.tag_for(elem_id);
    let el_data = doc.element(elem_id);
    let next_href = if el_data.is_some_and(|e| e.tag.eq_ignore_ascii_case("a")) {
        el_data.and_then(|e| e.attr("href")).or(active_href)
    } else {
        active_href
    };
    let mut children = Vec::new();
    let mut pending_text: Vec<InlineItem> = Vec::new();
    let mut pseudo_counters = CounterEnv::default();

    if let Some(before) = style_tree.before_style(elem_id)
        && let Some(block) = build_pseudo_block(
            doc,
            elem_id,
            before,
            container_tag,
            base_dir,
            &mut pseudo_counters,
        )
    {
        children.push(FlexGridItem::Block(block));
    }

    for child_id in doc.children(elem_id) {
        match &doc.get(child_id).data {
            NodeData::Element(el) => {
                let child_style = style_tree.get(child_id);
                if child_style.display == CssDisplay::None {
                    continue;
                }
                flush_anonymous_text_item(&mut pending_text, &style, container_tag, &mut children);
                let child_preserve = preserve_ws || el.tag.eq_ignore_ascii_case("pre");
                let child_href = if el.tag.eq_ignore_ascii_case("a") {
                    el.attr("href").or(next_href)
                } else {
                    next_href
                };

                if el.tag.eq_ignore_ascii_case("img") {
                    if let Some(replaced) =
                        build_img_node(doc, style_tree, child_id, base_dir, child_href, tag_map)
                    {
                        children.push(FlexGridItem::Replaced(replaced));
                    }
                } else if el.tag.eq_ignore_ascii_case("svg") {
                    if let Some(replaced) =
                        build_svg_node(doc, style_tree, child_id, child_href, tag_map)
                    {
                        children.push(FlexGridItem::Replaced(replaced));
                    }
                } else if is_flex_or_grid(child_style.display) {
                    let nested = build_flex_grid_node(
                        doc,
                        style_tree,
                        child_id,
                        child_preserve,
                        base_dir,
                        child_href,
                        tag_map,
                    );
                    children.push(FlexGridItem::FlexGrid(Box::new(nested)));
                } else if child_style.display == CssDisplay::Table {
                    let table = build_table_node(
                        doc,
                        style_tree,
                        child_id,
                        child_preserve,
                        base_dir,
                        child_href,
                        tag_map,
                    );
                    children.push(FlexGridItem::Table(table));
                } else {
                    // Per CSS Flexbox §4 & Grid §4, direct children (including `<span>`) are blockified.
                    let block = build_block_element(
                        doc,
                        style_tree,
                        child_id,
                        child_preserve,
                        base_dir,
                        child_href,
                        tag_map,
                    );
                    children.push(FlexGridItem::Block(block));
                }
            }
            NodeData::Text(raw) if preserve_ws || !raw.trim().is_empty() => {
                let text_style = style_tree.get(child_id).clone();
                let struct_node = match tag_map.tag_for(child_id) {
                    FragmentTag::Struct(sid) => Some(sid),
                    _ => None,
                };
                pending_text.push(InlineItem::Text {
                    text: raw.clone(),
                    style: text_style,
                    preserve_whitespace: preserve_ws || style.white_space.preserves_spaces(),
                    decorations: ActiveDecorations::default().merge_with(
                        style.text_decoration,
                        style.color,
                        1.0,
                    ),
                    inline_opacity: 1.0,
                    link_href: next_href.map(ToString::to_string),
                    struct_node,
                    link_struct_node: tag_map.link_node_for(child_id),
                });
            }
            _ => {}
        }
    }
    flush_anonymous_text_item(&mut pending_text, &style, container_tag, &mut children);

    if let Some(after) = style_tree.after_style(elem_id)
        && let Some(block) = build_pseudo_block(
            doc,
            elem_id,
            after,
            container_tag,
            base_dir,
            &mut pseudo_counters,
        )
    {
        children.push(FlexGridItem::Block(block));
    }

    // Stable sort by CSS `order` property (default 0 preserves DOM order).
    children.sort_by_key(|item| item.style().order);

    FlexGridNode {
        id: el_data.and_then(|e| e.id()).map(ToString::to_string),
        style,
        background_layers,
        children,
    }
}

fn flush_anonymous_text_item(
    pending: &mut Vec<InlineItem>,
    container_style: &ComputedStyle,
    container_tag: FragmentTag,
    out: &mut Vec<FlexGridItem>,
) {
    if pending.is_empty() {
        return;
    }
    let has_content = pending.iter().any(|item| match item {
        InlineItem::LineBreak { .. }
        | InlineItem::TargetCounter { .. }
        | InlineItem::Leader { .. }
        | InlineItem::FootnoteCall(_) => true,
        InlineItem::Text {
            text,
            preserve_whitespace,
            ..
        } => *preserve_whitespace || !text.trim().is_empty(),
    });
    if has_content {
        let mut anon_style = ComputedStyle {
            color: container_style.color,
            font_family: container_style.font_family.clone(),
            font_size: container_style.font_size,
            font_weight: container_style.font_weight,
            font_style: container_style.font_style,
            line_height: container_style.line_height,
            letter_spacing: container_style.letter_spacing,
            text_align: container_style.text_align,
            text_transform: container_style.text_transform,
            orphans: container_style.orphans,
            widows: container_style.widows,
            ..ComputedStyle::default()
        };
        anon_style.display = CssDisplay::Block;
        out.push(FlexGridItem::Block(BlockNode {
            id: None,
            tag: container_tag,
            style: anon_style.clone(),
            background_layers: Vec::new(),
            list_marker: None,
            is_hr: false,
            string_sets: Vec::new(),
            bookmark: None,
            children: vec![BlockChild::Inline {
                items: std::mem::take(pending),
                style: anon_style,
                tag: container_tag,
                anchors: Vec::new(),
                string_sets: Vec::new(),
            }],
        }));
    } else {
        pending.clear();
    }
}

/// Context attached to each leaf or container node inside a temporary `TaffyTree`.
enum TaffyItemCtx<'a> {
    Container(&'a FlexGridNode),
    Block(&'a BlockNode),
    Table(&'a TableNode),
    Replaced(&'a ReplacedNode),
}

struct ComputedTaffy<'a> {
    tree: TaffyTree<TaffyItemCtx<'a>>,
    root: TaffyNodeId,
    direct_children: Vec<TaffyNodeId>,
}

/// Builds a `TaffyTree` for `node` and computes layout at `border_box_width` (with unconstrained height).
fn compute_taffy_tree<'a>(
    node: &'a FlexGridNode,
    border_box_width: Pt,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
) -> ComputedTaffy<'a> {
    let mut tree: TaffyTree<TaffyItemCtx<'a>> = TaffyTree::new();
    tree.disable_rounding();

    let (root, direct_children) = build_taffy_subtree(&mut tree, node, true, border_box_width);

    let avail = Size {
        width: AvailableSpace::Definite(border_box_width.raw().max(1.0)),
        height: AvailableSpace::MaxContent,
    };

    let _ = tree.compute_layout_with_measure(
        root,
        avail,
        |known_dimensions, available_space, _node_id, node_context, _style| {
            let Some(ctx) = node_context else {
                return Size::ZERO;
            };
            measure_taffy_leaf(ctx, known_dimensions, available_space, font_cx, layout_cx)
        },
    );

    ComputedTaffy {
        tree,
        root,
        direct_children,
    }
}

fn build_taffy_subtree<'a>(
    tree: &mut TaffyTree<TaffyItemCtx<'a>>,
    node: &'a FlexGridNode,
    is_root: bool,
    root_border_box_width: Pt,
) -> (TaffyNodeId, Vec<TaffyNodeId>) {
    let bw = node.style.borders.widths();
    let h_chrome = bw.horizontal().raw() + node.style.padding.horizontal().raw();
    let content_ref_width = if is_root {
        Some(Pt((root_border_box_width.raw() - h_chrome).max(0.0)))
    } else if let Some(spec_w) = node.style.width.resolve(root_border_box_width) {
        let content_w = match node.style.box_sizing {
            CssBoxSizing::BorderBox => (spec_w.raw() - h_chrome).max(0.0),
            CssBoxSizing::ContentBox => spec_w.raw().max(0.0),
        };
        Some(Pt(content_w))
    } else {
        Some(Pt((root_border_box_width.raw() - h_chrome).max(0.0)))
    };

    let mut child_ids = Vec::with_capacity(node.children.len());
    for item in &node.children {
        let id = match item {
            FlexGridItem::FlexGrid(nested) => {
                let (nested_id, _) = build_taffy_subtree(
                    tree,
                    nested,
                    false,
                    content_ref_width.unwrap_or(root_border_box_width),
                );
                nested_id
            }
            FlexGridItem::Block(block) => {
                let style = to_taffy_style(&block.style, false, false, false, content_ref_width);
                tree.new_leaf_with_context(style, TaffyItemCtx::Block(block))
                    .expect("taffy leaf allocation cannot fail")
            }
            FlexGridItem::Table(table) => {
                let style = to_taffy_style(&table.style, false, true, false, content_ref_width);
                tree.new_leaf_with_context(style, TaffyItemCtx::Table(table))
                    .expect("taffy leaf allocation cannot fail")
            }
            FlexGridItem::Replaced(replaced) => {
                let style = to_taffy_replaced_style(replaced, content_ref_width);
                tree.new_leaf_with_context(style, TaffyItemCtx::Replaced(replaced))
                    .expect("taffy leaf allocation cannot fail")
            }
        };
        child_ids.push(id);
    }

    let mut container_style =
        to_taffy_style(&node.style, true, false, false, Some(root_border_box_width));
    if is_root {
        // Outer margins & width are already resolved by Charta's BFC; lock root border-box width.
        container_style.margin = tf::Rect::zero();
        container_style.box_sizing = tf::BoxSizing::BorderBox;
        container_style.size.width = Dimension::length(root_border_box_width.raw().max(1.0));
        container_style.min_size.width = Dimension::AUTO;
        container_style.max_size.width = Dimension::AUTO;
    }

    let root_id = tree
        .new_with_children(container_style, &child_ids)
        .expect("taffy container allocation cannot fail");
    let _ = tree.set_node_context(root_id, Some(TaffyItemCtx::Container(node)));
    (root_id, child_ids)
}

#[allow(clippy::too_many_lines)]
fn measure_taffy_leaf(
    ctx: &TaffyItemCtx<'_>,
    known_dimensions: Size<Option<f32>>,
    available_space: Size<AvailableSpace>,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
) -> Size<f32> {
    match ctx {
        TaffyItemCtx::Container(_) => Size::ZERO,
        TaffyItemCtx::Block(block) => {
            let (raw_min, raw_max) =
                measure_block_content_intrinsic_widths(block, font_cx, layout_cx);
            let content_w = match available_space.width {
                AvailableSpace::MinContent => raw_min,
                AvailableSpace::MaxContent => raw_max,
                AvailableSpace::Definite(avail) => {
                    let avail = avail.max(0.0);
                    if known_dimensions.width.is_some() {
                        avail
                    } else {
                        raw_max.min(avail).max(raw_min.min(avail))
                    }
                }
            };
            let content_h = if let Some(kh) = known_dimensions.height {
                let bw = block.style.borders.widths();
                (kh - bw.vertical().raw() - block.style.padding.vertical().raw()).max(0.0)
            } else if block.is_hr {
                1.0
            } else {
                let (h, _) = layout_unpaginated_children(
                    &block.children,
                    Pt::ZERO,
                    Pt(content_w.max(1.0)),
                    font_cx,
                    layout_cx,
                );
                h
            };
            Size {
                width: content_w.max(0.0),
                height: content_h.max(0.0),
            }
        }
        TaffyItemCtx::Table(table) => {
            let (raw_min, raw_max) = measure_table_intrinsic_widths(table, font_cx, layout_cx);
            let bw = table.style.borders.widths();
            let h_chrome = table.style.margin.horizontal().raw()
                + bw.horizontal().raw()
                + table.style.padding.horizontal().raw();
            let min_c = (raw_min - h_chrome).max(0.0);
            let max_c = (raw_max - h_chrome).max(min_c);

            let content_w = match available_space.width {
                AvailableSpace::MinContent => min_c,
                AvailableSpace::MaxContent => max_c,
                AvailableSpace::Definite(avail) => {
                    let avail = avail.max(1.0);
                    if known_dimensions.width.is_some() {
                        avail
                    } else {
                        max_c.min(avail).max(min_c.min(avail))
                    }
                }
            };
            let (h, _) = layout_unpaginated_table(
                table,
                Pt::ZERO,
                Pt(content_w.max(1.0)),
                font_cx,
                layout_cx,
            );
            Size {
                width: content_w.max(0.0),
                height: h.max(0.0),
            }
        }
        TaffyItemCtx::Replaced(replaced) => {
            let nat_w = replaced
                .attr_width
                .unwrap_or(replaced.natural_width)
                .raw()
                .max(1.0);
            let nat_h = replaced
                .attr_height
                .unwrap_or(replaced.natural_height)
                .raw()
                .max(1.0);
            let ratio = replaced.style.aspect_ratio.unwrap_or(nat_w / nat_h);

            let bw = replaced.style.borders.widths();
            let h_inset = bw.horizontal().raw() + replaced.style.padding.horizontal().raw();
            let v_inset = bw.vertical().raw() + replaced.style.padding.vertical().raw();

            let known_width = known_dimensions.width.map(|w| (w - h_inset).max(0.0));
            let known_height = known_dimensions.height.map(|h| (h - v_inset).max(0.0));

            let (w, h) = match (known_width, known_height) {
                (Some(w), Some(h)) => (w, h),
                (Some(w), None) => (w, if ratio > 0.0 { w / ratio } else { nat_h }),
                (None, Some(h)) => (if ratio > 0.0 { h * ratio } else { nat_w }, h),
                (None, None) => match available_space.width {
                    AvailableSpace::MinContent | AvailableSpace::MaxContent => (nat_w, nat_h),
                    AvailableSpace::Definite(avail) => {
                        let avail = avail.max(0.0);
                        if nat_w > avail
                            && avail > 0.0
                            && !matches!(replaced.style.max_width, SizeValue::Auto)
                        {
                            (avail, if ratio > 0.0 { avail / ratio } else { nat_h })
                        } else {
                            (nat_w, nat_h)
                        }
                    }
                },
            };
            Size {
                width: w.max(0.0),
                height: h.max(0.0),
            }
        }
    }
}

/// Computes content-box `(min_content, max_content)` width of a `BlockNode`'s children
/// (excluding the block's own margin/border/padding, because Taffy adds those).
fn measure_block_content_intrinsic_widths(
    block: &BlockNode,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
) -> (f32, f32) {
    let mut min_w = 0.0_f32;
    let mut max_w = 0.0_f32;
    for child in &block.children {
        let (c_min, c_max) = match child {
            BlockChild::Inline { items, style, .. } => {
                let prepared =
                    crate::inline::PreparedInline::prepare(items, style, font_cx, layout_cx);
                prepared.content_widths()
            }
            BlockChild::Block(b) => measure_block_intrinsic_widths(b, font_cx, layout_cx),
            BlockChild::Table(t) => measure_table_intrinsic_widths(t, font_cx, layout_cx),
            BlockChild::FlexGrid(fg) => measure_flex_grid_intrinsic_widths(fg, font_cx, layout_cx),
            BlockChild::Replaced(r) => measure_replaced_intrinsic_widths(r),
            BlockChild::RunningElement { .. } => (0.0, 0.0),
        };
        min_w = min_w.max(c_min);
        max_w = max_w.max(c_max);
    }
    (min_w, max_w)
}

/// Computes outer `(min_content, max_content)` width of a [`FlexGridNode`] (for tables or nested containers).
pub(crate) fn measure_flex_grid_intrinsic_widths(
    node: &FlexGridNode,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
) -> (f32, f32) {
    let bw = node.style.borders.widths();
    let chrome = node.style.margin.horizontal().raw()
        + bw.horizontal().raw()
        + node.style.padding.horizontal().raw();

    if let SizeValue::Length(pt) = node.style.width {
        let w = match node.style.box_sizing {
            CssBoxSizing::BorderBox => pt.raw().max(0.0) + node.style.margin.horizontal().raw(),
            CssBoxSizing::ContentBox => pt.raw().max(0.0) + chrome,
        };
        return (w, w);
    }

    let is_row = matches!(
        node.style.display,
        CssDisplay::Grid | CssDisplay::InlineGrid
    ) || matches!(
        node.style.flex_direction,
        CssFlexDirection::Row | CssFlexDirection::RowReverse
    );

    let gap_x = match &node.style.column_gap {
        SizeValue::Length(pt) => pt.raw().max(0.0),
        SizeValue::Calc(expr) if expr.is_percent_free() => expr.evaluate(Pt::ZERO).raw().max(0.0),
        SizeValue::Auto | SizeValue::Percent(_) | SizeValue::Calc(_) => 0.0,
    };

    let mut min_w = 0.0_f32;
    let mut max_w = 0.0_f32;
    for (idx, item) in node.children.iter().enumerate() {
        let (c_min, c_max) = match item {
            FlexGridItem::FlexGrid(fg) => {
                measure_flex_grid_intrinsic_widths(fg, font_cx, layout_cx)
            }
            FlexGridItem::Block(b) => measure_block_intrinsic_widths(b, font_cx, layout_cx),
            FlexGridItem::Table(t) => measure_table_intrinsic_widths(t, font_cx, layout_cx),
            FlexGridItem::Replaced(r) => measure_replaced_intrinsic_widths(r),
        };
        if is_row {
            min_w = min_w.max(c_min);
            if idx > 0 {
                max_w += gap_x;
            }
            max_w += c_max;
        } else {
            min_w = min_w.max(c_min);
            max_w = max_w.max(c_max);
        }
    }

    (min_w + chrome, max_w + chrome)
}

/// Measures the full unsplit height of a [`FlexGridNode`] at `container_width`.
pub(crate) fn measure_flex_grid_height(
    node: &FlexGridNode,
    container_width: Pt,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
) -> f32 {
    let (border_box_w, _) = resolve_outer_flex_grid_box(&node.style, Pt::ZERO, container_width);
    let computed = compute_taffy_tree(node, border_box_w, font_cx, layout_cx);
    computed
        .tree
        .layout(computed.root)
        .map_or(0.0, |l| l.size.height.max(0.0))
}

/// Measures the minimum starting height of a [`FlexGridNode`] (its first row/band + top chrome).
pub(crate) fn measure_flex_grid_min_start_height(
    node: &FlexGridNode,
    container_width: Pt,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
) -> f32 {
    let (border_box_w, _) = resolve_outer_flex_grid_box(&node.style, Pt::ZERO, container_width);
    let computed = compute_taffy_tree(node, border_box_w, font_cx, layout_cx);
    let root_h = computed
        .tree
        .layout(computed.root)
        .map_or(0.0, |l| l.size.height.max(0.0));
    if node.style.break_inside == BreakRule::Avoid || computed.direct_children.is_empty() {
        return root_h;
    }

    let bands = group_direct_children_into_bands(&computed);
    bands.first().map_or(root_h, |b| b.bottom.max(0.0))
}

/// Lays out a [`FlexGridNode`] without page splitting (for table cells & nested unsplit boxes).
pub(crate) fn layout_unpaginated_flex_grid(
    node: &FlexGridNode,
    container_x: Pt,
    container_width: Pt,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
) -> (f32, Vec<Fragment>) {
    let (border_box_w, border_box_x) =
        resolve_outer_flex_grid_box(&node.style, container_x, container_width);
    let computed = compute_taffy_tree(node, border_box_w, font_cx, layout_cx);
    let total_h = computed
        .tree
        .layout(computed.root)
        .map_or(0.0, |l| l.size.height.max(0.0));

    let mut out = Vec::new();
    emit_taffy_node_unsplit(
        &computed.tree,
        computed.root,
        border_box_x.raw(),
        0.0,
        font_cx,
        layout_cx,
        &mut out,
    );
    (total_h, out)
}

/// Lays out and paginates a [`FlexGridNode`] across pages with row/band-level and
/// multi-column item fragmentation.
#[allow(clippy::too_many_lines)]
pub(crate) fn layout_flex_grid_paginated(
    paginator: &mut Paginator<'_>,
    node: &FlexGridNode,
    mut container_x: Pt,
    mut container_width: Pt,
) -> Result<(), LayoutError> {
    let style = &node.style;

    let initial_ox = paginator.current_page().style.margin.left;
    let initial_cw = paginator.current_page().style.content_width();
    let matches_page_box = (container_x.raw() - initial_ox.raw()).abs() < 0.05
        && (container_width.raw() - initial_cw.raw()).abs() < 0.05;

    let switched = paginator.switch_page_name(style.page.as_deref())?;
    paginator.apply_forced_break(style.break_before)?;
    if (switched || style.break_before.is_forced()) && matches_page_box {
        container_x = paginator.current_page().style.margin.left;
        container_width = paginator.current_page().style.content_width();
    }

    if let Some(id) = &node.id {
        let (_, origin_y) = paginator.content_origin();
        paginator.record_anchor(
            id,
            container_x,
            Pt(origin_y.raw() + paginator.cursor_y.raw()),
        );
    }
    paginator.record_element_counter_reset(style);

    let (border_box_w, border_box_x) =
        resolve_outer_flex_grid_box(style, container_x, container_width);

    let computed = compute_taffy_tree(
        node,
        border_box_w,
        paginator.font_cx,
        &mut paginator.layout_cx,
    );
    let total_h = computed
        .tree
        .layout(computed.root)
        .map_or(0.0, |l| l.size.height.max(0.0));

    // Check `break-inside: avoid` before committing top margin.
    if paginator.page_has_content {
        let margin_gap = paginator.peek_collapsed_margin(style.margin.top);
        let remaining = paginator.remaining_height();
        let page_h = paginator.base_page.content_height().raw();
        if style.break_inside == BreakRule::Avoid
            && margin_gap + total_h > remaining + 0.05
            && total_h <= page_h + 0.05
        {
            paginator.new_page()?;
        }
    }

    paginator.apply_collapsed_margin(style.margin.top);

    // Fast path: the entire Flex/Grid container fits on the current page!
    if total_h <= paginator.remaining_height() + 0.05 || computed.direct_children.is_empty() {
        let (_, origin_y) = paginator.content_origin();
        let top_y = origin_y.raw() + paginator.cursor_y.raw();
        let mut frags = Vec::new();
        emit_taffy_node_unsplit(
            &computed.tree,
            computed.root,
            border_box_x.raw(),
            top_y,
            paginator.font_cx,
            &mut paginator.layout_cx,
            &mut frags,
        );
        paginator.current_page_mut().fragments.extend(frags);
        paginator.cursor_y = Pt(paginator.cursor_y.raw() + total_h);
        if total_h > 0.0 || has_visible_box(style, &node.background_layers) {
            paginator.page_has_content = true;
        }
        paginator.pending_margin_bottom =
            crate::block::collapse_margins(paginator.pending_margin_bottom, style.margin.bottom);
        if style.break_after == BreakRule::Always && paginator.page_has_content {
            paginator.new_page()?;
        }
        return Ok(());
    }

    // Fragmented multi-page path: slice the container chrome and emit row/track bands across pages.
    let bw = style.borders.widths();
    let top_chrome = bw.top.raw() + style.padding.top.raw();
    let bottom_chrome = bw.bottom.raw() + style.padding.bottom.raw();
    let has_chrome = has_active_layer(style, &node.background_layers);

    if has_chrome {
        paginator.open_box_slice(border_box_x, border_box_w, style, &node.background_layers);
    }
    if top_chrome > 0.0 {
        paginator.cursor_y = Pt(paginator.cursor_y.raw() + top_chrome);
        paginator.pending_margin_bottom = Pt::ZERO;
        paginator.page_has_content = true;
    }

    let bands = group_direct_children_into_bands(&computed);
    let page_h = paginator.base_page.content_height().raw();
    let mut prev_band_bottom = top_chrome;

    for band in &bands {
        let band_h = (band.bottom - band.top).max(0.0);
        let inter_gap = (band.top - prev_band_bottom).max(0.0);

        if inter_gap + band_h <= paginator.remaining_height() + 0.05 {
            // Whole band fits on the current page.
            paginator.cursor_y = Pt(paginator.cursor_y.raw() + inter_gap);
            emit_band_unsplit(paginator, &computed.tree, band, border_box_x.raw());
            paginator.cursor_y = Pt(paginator.cursor_y.raw() + band_h);
            paginator.page_has_content = true;
        } else if band_h <= page_h + 0.05 && paginator.page_has_content {
            // Whole band fits cleanly on a fresh page (inter-band gap truncates at break).
            paginator.new_page()?;
            emit_band_unsplit(paginator, &computed.tree, band, border_box_x.raw());
            paginator.cursor_y = Pt(paginator.cursor_y.raw() + band_h);
            paginator.page_has_content = true;
        } else {
            // Single band exceeds remaining height AND exceeds a page (e.g., 2-column multi-page
            // flex layout or a tall column item): fragment each item across synchronized pages!
            if paginator.page_has_content && paginator.remaining_height() < 24.0 {
                paginator.new_page()?;
            } else {
                paginator.cursor_y = Pt(paginator.cursor_y.raw() + inter_gap);
            }

            let start_page_idx = paginator.current_page_index();
            let start_cursor_y = paginator.cursor_y;
            let saved_boxes = std::mem::take(&mut paginator.active_boxes);
            let mut max_end_page = start_page_idx;
            let mut max_end_y = start_cursor_y;

            for &child_taffy_id in &band.items {
                let child_layout = *computed.tree.layout(child_taffy_id).expect("valid layout");
                let child_x = Pt(border_box_x.raw() + child_layout.location.x);
                let child_w = Pt(child_layout.size.width.max(1.0));
                let item_y_offset = (child_layout.location.y - band.top).max(0.0);

                paginator.set_cursor(
                    start_page_idx,
                    Pt(start_cursor_y.raw() + item_y_offset),
                    true,
                );

                if let Some(ctx) = computed.tree.get_node_context(child_taffy_id) {
                    layout_taffy_item_paginated(paginator, ctx, child_x, child_w)?;
                }

                let end_page = paginator.current_page_index();
                let end_y = paginator.cursor_y;
                if end_page > max_end_page
                    || (end_page == max_end_page && end_y.raw() > max_end_y.raw())
                {
                    max_end_page = end_page;
                    max_end_y = end_y;
                }
            }

            paginator.restore_boxes_after_band(saved_boxes, start_page_idx, max_end_page);
            paginator.set_cursor(max_end_page, max_end_y, true);
        }

        prev_band_bottom = band.bottom;
    }

    if bottom_chrome > 0.0 {
        paginator.cursor_y = Pt(paginator.cursor_y.raw() + bottom_chrome);
        paginator.page_has_content = true;
    }

    if has_chrome {
        paginator.close_box_slice();
    }

    paginator.pending_margin_bottom =
        crate::block::collapse_margins(paginator.pending_margin_bottom, style.margin.bottom);
    if style.break_after == BreakRule::Always && paginator.page_has_content {
        paginator.new_page()?;
    }

    Ok(())
}

fn layout_taffy_item_paginated(
    paginator: &mut Paginator<'_>,
    ctx: &TaffyItemCtx<'_>,
    item_x: Pt,
    item_w: Pt,
) -> Result<(), LayoutError> {
    match ctx {
        TaffyItemCtx::Container(nested) => {
            // Strip outer horizontal margins/width since Taffy already placed `item_x`/`item_w`.
            let mut adjusted = (*nested).clone();
            adjusted.style.margin.left = Pt::ZERO;
            adjusted.style.margin.right = Pt::ZERO;
            adjusted.style.margin.top = Pt::ZERO;
            adjusted.style.margin.bottom = Pt::ZERO;
            adjusted.style.margin_left_auto = false;
            adjusted.style.margin_right_auto = false;
            adjusted.style.width = SizeValue::Length(item_w);
            adjusted.style.box_sizing = CssBoxSizing::BorderBox;
            layout_flex_grid_paginated(paginator, &adjusted, item_x, item_w)
        }
        TaffyItemCtx::Block(block) => {
            let mut adjusted = (*block).clone();
            adjusted.style.margin.left = Pt::ZERO;
            adjusted.style.margin.right = Pt::ZERO;
            adjusted.style.margin.top = Pt::ZERO;
            adjusted.style.margin.bottom = Pt::ZERO;
            adjusted.style.margin_left_auto = false;
            adjusted.style.margin_right_auto = false;
            adjusted.style.width = SizeValue::Length(item_w);
            adjusted.style.box_sizing = CssBoxSizing::BorderBox;
            paginator.layout_block(&adjusted, item_x, item_w, false)
        }
        TaffyItemCtx::Table(table) => {
            let mut adjusted = (*table).clone();
            adjusted.style.margin.left = Pt::ZERO;
            adjusted.style.margin.right = Pt::ZERO;
            adjusted.style.margin.top = Pt::ZERO;
            adjusted.style.margin.bottom = Pt::ZERO;
            adjusted.style.margin_left_auto = false;
            adjusted.style.margin_right_auto = false;
            adjusted.style.width = SizeValue::Length(item_w);
            layout_table_paginated(paginator, &adjusted, item_x, item_w)
        }
        TaffyItemCtx::Replaced(replaced) => {
            let mut adjusted = (*replaced).clone();
            adjusted.style.margin.left = Pt::ZERO;
            adjusted.style.margin.right = Pt::ZERO;
            adjusted.style.margin.top = Pt::ZERO;
            adjusted.style.margin.bottom = Pt::ZERO;
            adjusted.style.width = SizeValue::Length(item_w);
            adjusted.style.box_sizing = CssBoxSizing::BorderBox;
            paginator.layout_replaced(&adjusted, item_x, item_w)
        }
    }
}

struct VisualBand {
    top: f32,
    bottom: f32,
    items: Vec<TaffyNodeId>,
}

fn group_direct_children_into_bands(computed: &ComputedTaffy<'_>) -> Vec<VisualBand> {
    let mut positioned: Vec<(f32, f32, f32, TaffyNodeId)> = computed
        .direct_children
        .iter()
        .filter_map(|&id| {
            let l = computed.tree.layout(id).ok()?;
            Some((
                l.location.y,
                l.location.y + l.size.height.max(0.0),
                l.location.x,
                id,
            ))
        })
        .collect();

    positioned.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.2.total_cmp(&b.2)));

    let mut bands: Vec<VisualBand> = Vec::new();
    for (top, bottom, _x, id) in positioned {
        if let Some(last) = bands.last_mut()
            && top < last.bottom - 0.5
        {
            last.bottom = last.bottom.max(bottom);
            last.items.push(id);
            continue;
        }
        bands.push(VisualBand {
            top,
            bottom,
            items: vec![id],
        });
    }
    bands
}

fn emit_band_unsplit(
    paginator: &mut Paginator<'_>,
    tree: &TaffyTree<TaffyItemCtx<'_>>,
    band: &VisualBand,
    container_x: f32,
) {
    let (_, origin_y) = paginator.content_origin();
    let band_origin_y = origin_y.raw() + paginator.cursor_y.raw();
    let mut frags = Vec::new();
    for &child_id in &band.items {
        if let Ok(layout) = tree.layout(child_id) {
            let abs_x = container_x + layout.location.x;
            let abs_y = band_origin_y + (layout.location.y - band.top);
            emit_taffy_node_unsplit_at(
                tree,
                child_id,
                abs_x,
                abs_y,
                paginator.font_cx,
                &mut paginator.layout_cx,
                &mut frags,
            );
        }
    }
    paginator.current_page_mut().fragments.extend(frags);
}

fn emit_taffy_node_unsplit(
    tree: &TaffyTree<TaffyItemCtx<'_>>,
    node_id: TaffyNodeId,
    abs_x: f32,
    abs_y: f32,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
    out: &mut Vec<Fragment>,
) {
    emit_taffy_node_unsplit_at(tree, node_id, abs_x, abs_y, font_cx, layout_cx, out);
}

#[allow(clippy::too_many_lines)]
fn emit_taffy_node_unsplit_at(
    tree: &TaffyTree<TaffyItemCtx<'_>>,
    node_id: TaffyNodeId,
    abs_x: f32,
    abs_y: f32,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
    out: &mut Vec<Fragment>,
) {
    let Ok(layout) = tree.layout(node_id) else {
        return;
    };
    let w = layout.size.width.max(0.0);
    let h = layout.size.height.max(0.0);

    let Some(ctx) = tree.get_node_context(node_id) else {
        return;
    };

    match ctx {
        TaffyItemCtx::Container(fg) => {
            let mut inner = Vec::new();
            if let Ok(children) = tree.children(node_id) {
                for child_id in children {
                    if let Ok(cl) = tree.layout(child_id) {
                        emit_taffy_node_unsplit_at(
                            tree,
                            child_id,
                            abs_x + cl.location.x,
                            abs_y + cl.location.y,
                            font_cx,
                            layout_cx,
                            &mut inner,
                        );
                    }
                }
            }
            let box_rect = Rect {
                x: Pt(abs_x),
                y: Pt(abs_y),
                width: Pt(w),
                height: Pt(h),
            };
            wrap_unpaginated_box(box_rect, &fg.style, &fg.background_layers, inner, out);
        }
        TaffyItemCtx::Block(block) => {
            let mut inner = Vec::new();
            if !block.is_hr {
                let bw = block.style.borders.widths();
                let inner_x = Pt(abs_x + bw.left.raw() + block.style.padding.left.raw());
                let inner_y = abs_y + bw.top.raw() + block.style.padding.top.raw();
                let inner_w = Pt((w
                    - bw.horizontal().raw()
                    - block.style.padding.horizontal().raw())
                .max(1.0));
                let (_, mut inner_frags) = layout_unpaginated_children(
                    &block.children,
                    inner_x,
                    inner_w,
                    font_cx,
                    layout_cx,
                );
                translate_fragments(&mut inner_frags, 0.0, inner_y);
                inner = inner_frags;
            }
            let box_rect = Rect {
                x: Pt(abs_x),
                y: Pt(abs_y),
                width: Pt(w),
                height: Pt(h),
            };
            wrap_unpaginated_box(box_rect, &block.style, &block.background_layers, inner, out);
        }
        TaffyItemCtx::Table(table) => {
            let (_, mut t_frags) =
                layout_unpaginated_table(table, Pt(abs_x), Pt(w.max(1.0)), font_cx, layout_cx);
            translate_fragments(&mut t_frags, 0.0, abs_y);
            out.extend(t_frags);
        }
        TaffyItemCtx::Replaced(replaced) => {
            let bw = replaced.style.borders.widths();
            let box_rect = Rect {
                x: Pt(abs_x),
                y: Pt(abs_y),
                width: Pt(w),
                height: Pt(h),
            };
            let mut inner = Vec::new();
            if replaced.style.visibility == Visibility::Visible {
                let content_rect = Rect {
                    x: Pt(abs_x + bw.left.raw() + replaced.style.padding.left.raw()),
                    y: Pt(abs_y + bw.top.raw() + replaced.style.padding.top.raw()),
                    width: Pt((w
                        - bw.horizontal().raw()
                        - replaced.style.padding.horizontal().raw())
                    .max(1.0)),
                    height: Pt(
                        (h - bw.vertical().raw() - replaced.style.padding.vertical().raw())
                            .max(1.0),
                    ),
                };
                let (draw_rect, clip_rect) = crate::media::compute_object_fit(
                    content_rect,
                    replaced.natural_width,
                    replaced.natural_height,
                    replaced.style.object_fit,
                );
                inner.push(Fragment {
                    rect: draw_rect,
                    kind: FragmentKind::Image {
                        source: replaced.source.clone(),
                        clip_rect,
                    },
                    tag: replaced.tag,
                });
            }
            wrap_unpaginated_box(
                box_rect,
                &replaced.style,
                &replaced.background_layers,
                inner,
                out,
            );
            let _ = layout_replaced_unpaginated;
        }
    }
}

/// Resolves outer border-box `(width, x)` of a Flex/Grid container inside its parent BFC.
fn resolve_outer_flex_grid_box(
    style: &ComputedStyle,
    container_x: Pt,
    container_width: Pt,
) -> (Pt, Pt) {
    let bw = style.borders.widths();
    let h_chrome = bw.horizontal().raw() + style.padding.horizontal().raw();
    let avail_border_box = (container_width.raw() - style.margin.horizontal().raw()).max(1.0);

    let mut border_box_w = if let Some(spec_w) = style.width.resolve(container_width) {
        let raw = match style.box_sizing {
            CssBoxSizing::BorderBox => spec_w.raw(),
            CssBoxSizing::ContentBox => spec_w.raw() + h_chrome,
        };
        raw.min(avail_border_box).max(1.0)
    } else {
        avail_border_box
    };

    if let Some(max_w) = style.max_width.resolve(container_width) {
        let cap = match style.box_sizing {
            CssBoxSizing::BorderBox => max_w.raw(),
            CssBoxSizing::ContentBox => max_w.raw() + h_chrome,
        };
        border_box_w = border_box_w.min(cap.max(1.0));
    }
    if let Some(min_w) = style.min_width.resolve(container_width) {
        let floor = match style.box_sizing {
            CssBoxSizing::BorderBox => min_w.raw(),
            CssBoxSizing::ContentBox => min_w.raw() + h_chrome,
        };
        border_box_w = border_box_w.max(floor.min(avail_border_box));
    }

    let border_box_x = if style.margin_left_auto && style.margin_right_auto {
        Pt(container_x.raw() + ((container_width.raw() - border_box_w).max(0.0)) * 0.5)
    } else if style.margin_left_auto {
        let right_edge = container_x.raw() + container_width.raw() - style.margin.right.raw();
        Pt((right_edge - border_box_w).max(container_x.raw()))
    } else {
        Pt(container_x.raw() + style.margin.left.raw())
    };

    (Pt(border_box_w), border_box_x)
}

fn to_taffy_replaced_style(
    replaced: &ReplacedNode,
    parent_content_width: Option<Pt>,
) -> TaffyStyle {
    let mut style = to_taffy_style(&replaced.style, false, false, true, parent_content_width);
    let (nat_w, nat_h) = resolve_replaced_content_size(replaced, Pt(10000.0), None);
    if style.aspect_ratio.is_none() && nat_h.raw() > 0.0 {
        style.aspect_ratio = Some(nat_w.raw() / nat_h.raw());
    }
    if matches!(replaced.style.width, SizeValue::Auto)
        && let Some(aw) = replaced.attr_width
    {
        style.size.width = Dimension::length(aw.raw());
    }
    if matches!(replaced.style.height, SizeValue::Auto)
        && let Some(ah) = replaced.attr_height
    {
        style.size.height = Dimension::length(ah.raw());
    }
    style
}

#[allow(clippy::too_many_lines)]
fn to_taffy_style(
    css: &ComputedStyle,
    is_container: bool,
    is_table: bool,
    is_replaced: bool,
    parent_content_width: Option<Pt>,
) -> TaffyStyle {
    let display = if is_container {
        match css.display {
            CssDisplay::Grid | CssDisplay::InlineGrid => tf::Display::Grid,
            _ => tf::Display::Flex,
        }
    } else {
        tf::Display::Block
    };

    let bw = css.borders.widths();

    TaffyStyle {
        display,
        item_is_table: is_table,
        item_is_replaced: is_replaced,
        box_sizing: match css.box_sizing {
            CssBoxSizing::ContentBox => tf::BoxSizing::ContentBox,
            CssBoxSizing::BorderBox => tf::BoxSizing::BorderBox,
        },
        size: Size {
            width: size_to_dim(&css.width, parent_content_width),
            height: size_to_dim(&css.height, None),
        },
        min_size: Size {
            width: size_to_dim(&css.min_width, parent_content_width),
            height: size_to_dim(&css.min_height, None),
        },
        max_size: Size {
            width: size_to_dim(&css.max_width, parent_content_width),
            height: size_to_dim(&css.max_height, None),
        },
        aspect_ratio: css.aspect_ratio,
        margin: tf::Rect {
            left: if css.margin_left_auto {
                LengthPercentageAuto::AUTO
            } else {
                LengthPercentageAuto::length(css.margin.left.raw())
            },
            right: if css.margin_right_auto {
                LengthPercentageAuto::AUTO
            } else {
                LengthPercentageAuto::length(css.margin.right.raw())
            },
            top: if css.margin_top_auto {
                LengthPercentageAuto::AUTO
            } else {
                LengthPercentageAuto::length(css.margin.top.raw())
            },
            bottom: if css.margin_bottom_auto {
                LengthPercentageAuto::AUTO
            } else {
                LengthPercentageAuto::length(css.margin.bottom.raw())
            },
        },
        padding: tf::Rect {
            left: LengthPercentage::length(css.padding.left.raw().max(0.0)),
            right: LengthPercentage::length(css.padding.right.raw().max(0.0)),
            top: LengthPercentage::length(css.padding.top.raw().max(0.0)),
            bottom: LengthPercentage::length(css.padding.bottom.raw().max(0.0)),
        },
        border: tf::Rect {
            left: LengthPercentage::length(bw.left.raw().max(0.0)),
            right: LengthPercentage::length(bw.right.raw().max(0.0)),
            top: LengthPercentage::length(bw.top.raw().max(0.0)),
            bottom: LengthPercentage::length(bw.bottom.raw().max(0.0)),
        },
        flex_direction: match (
            css.flex_direction,
            css.direction == charta_css::Direction::Rtl,
        ) {
            (CssFlexDirection::Row, false) | (CssFlexDirection::RowReverse, true) => {
                tf::FlexDirection::Row
            }
            (CssFlexDirection::Row, true) | (CssFlexDirection::RowReverse, false) => {
                tf::FlexDirection::RowReverse
            }
            (CssFlexDirection::Column, _) => tf::FlexDirection::Column,
            (CssFlexDirection::ColumnReverse, _) => tf::FlexDirection::ColumnReverse,
        },
        flex_wrap: match css.flex_wrap {
            CssFlexWrap::NoWrap => tf::FlexWrap::NoWrap,
            CssFlexWrap::Wrap => tf::FlexWrap::Wrap,
            CssFlexWrap::WrapReverse => tf::FlexWrap::WrapReverse,
        },
        flex_grow: css.flex_grow,
        flex_shrink: css.flex_shrink,
        flex_basis: size_to_dim(&css.flex_basis, parent_content_width),
        justify_content: Some(match css.justify_content {
            CssJustifyContent::FlexStart => tf::JustifyContent::FlexStart,
            CssJustifyContent::FlexEnd => tf::JustifyContent::FlexEnd,
            CssJustifyContent::Center => tf::JustifyContent::Center,
            CssJustifyContent::SpaceBetween => tf::JustifyContent::SpaceBetween,
            CssJustifyContent::SpaceAround => tf::JustifyContent::SpaceAround,
            CssJustifyContent::SpaceEvenly => tf::JustifyContent::SpaceEvenly,
            CssJustifyContent::Stretch => tf::JustifyContent::Stretch,
        }),
        align_items: Some(match css.align_items {
            CssAlignItems::Stretch => tf::AlignItems::Stretch,
            CssAlignItems::FlexStart => tf::AlignItems::FlexStart,
            CssAlignItems::FlexEnd => tf::AlignItems::FlexEnd,
            CssAlignItems::Center => tf::AlignItems::Center,
            CssAlignItems::Baseline => tf::AlignItems::Baseline,
        }),
        align_self: match css.align_self {
            CssAlignSelf::Auto => None,
            CssAlignSelf::Stretch => Some(tf::AlignSelf::Stretch),
            CssAlignSelf::FlexStart => Some(tf::AlignSelf::FlexStart),
            CssAlignSelf::FlexEnd => Some(tf::AlignSelf::FlexEnd),
            CssAlignSelf::Center => Some(tf::AlignSelf::Center),
            CssAlignSelf::Baseline => Some(tf::AlignSelf::Baseline),
        },
        align_content: Some(match css.align_content {
            CssAlignContent::Stretch => tf::AlignContent::Stretch,
            CssAlignContent::FlexStart => tf::AlignContent::FlexStart,
            CssAlignContent::FlexEnd => tf::AlignContent::FlexEnd,
            CssAlignContent::Center => tf::AlignContent::Center,
            CssAlignContent::SpaceBetween => tf::AlignContent::SpaceBetween,
            CssAlignContent::SpaceAround => tf::AlignContent::SpaceAround,
            CssAlignContent::SpaceEvenly => tf::AlignContent::SpaceEvenly,
        }),
        justify_items: Some(match css.justify_items {
            CssJustifyItems::Stretch => tf::AlignItems::Stretch,
            CssJustifyItems::Start => tf::AlignItems::Start,
            CssJustifyItems::End => tf::AlignItems::End,
            CssJustifyItems::Center => tf::AlignItems::Center,
        }),
        justify_self: match css.justify_self {
            CssJustifySelf::Auto => None,
            CssJustifySelf::Start => Some(tf::AlignSelf::Start),
            CssJustifySelf::End => Some(tf::AlignSelf::End),
            CssJustifySelf::Center => Some(tf::AlignSelf::Center),
            CssJustifySelf::Stretch => Some(tf::AlignSelf::Stretch),
        },
        gap: Size {
            width: size_to_lp(&css.column_gap, parent_content_width),
            height: size_to_lp(&css.row_gap, None),
        },
        grid_template_columns: css
            .grid_template_columns
            .iter()
            .map(to_taffy_grid_entry)
            .collect(),
        grid_template_rows: css
            .grid_template_rows
            .iter()
            .map(to_taffy_grid_entry)
            .collect(),
        grid_auto_columns: css
            .grid_auto_columns
            .iter()
            .copied()
            .map(to_taffy_track_size)
            .collect(),
        grid_auto_rows: css
            .grid_auto_rows
            .iter()
            .copied()
            .map(to_taffy_track_size)
            .collect(),
        grid_auto_flow: match css.grid_auto_flow {
            CssGridAutoFlow::Row => tf::GridAutoFlow::Row,
            CssGridAutoFlow::Column => tf::GridAutoFlow::Column,
            CssGridAutoFlow::RowDense => tf::GridAutoFlow::RowDense,
            CssGridAutoFlow::ColumnDense => tf::GridAutoFlow::ColumnDense,
        },
        grid_column: Line {
            start: to_taffy_grid_placement(css.grid_column_start),
            end: to_taffy_grid_placement(css.grid_column_end),
        },
        grid_row: Line {
            start: to_taffy_grid_placement(css.grid_row_start),
            end: to_taffy_grid_placement(css.grid_row_end),
        },
        ..TaffyStyle::DEFAULT
    }
}

fn size_to_dim(sz: &SizeValue, reference: Option<Pt>) -> Dimension {
    match sz {
        SizeValue::Auto => Dimension::AUTO,
        SizeValue::Length(pt) => Dimension::length(pt.raw().max(0.0)),
        SizeValue::Percent(pct) => Dimension::percent(*pct / 100.0),
        SizeValue::Calc(expr) => {
            if expr.is_percent_free() {
                Dimension::length(expr.evaluate(Pt::ZERO).raw().max(0.0))
            } else if let Some(ref_pt) = reference {
                Dimension::length(expr.evaluate(ref_pt).raw().max(0.0))
            } else {
                Dimension::AUTO
            }
        }
    }
}

fn size_to_lp(sz: &SizeValue, reference: Option<Pt>) -> LengthPercentage {
    match sz {
        SizeValue::Auto => LengthPercentage::length(0.0),
        SizeValue::Length(pt) => LengthPercentage::length(pt.raw().max(0.0)),
        SizeValue::Percent(pct) => LengthPercentage::percent(*pct / 100.0),
        SizeValue::Calc(expr) => {
            let ref_pt = reference.unwrap_or(Pt::ZERO);
            LengthPercentage::length(expr.evaluate(ref_pt).raw().max(0.0))
        }
    }
}

fn to_taffy_min_breadth(b: CssGridTrackBreadth) -> MinTrackSizingFunction {
    match b {
        CssGridTrackBreadth::Auto | CssGridTrackBreadth::Fr(_) => MinTrackSizingFunction::AUTO,
        CssGridTrackBreadth::MinContent => MinTrackSizingFunction::MIN_CONTENT,
        CssGridTrackBreadth::MaxContent => MinTrackSizingFunction::MAX_CONTENT,
        CssGridTrackBreadth::Length(pt) => MinTrackSizingFunction::length(pt.raw().max(0.0)),
        CssGridTrackBreadth::Percent(pct) => MinTrackSizingFunction::percent(pct / 100.0),
    }
}

fn to_taffy_max_breadth(b: CssGridTrackBreadth) -> MaxTrackSizingFunction {
    match b {
        CssGridTrackBreadth::Auto => MaxTrackSizingFunction::AUTO,
        CssGridTrackBreadth::MinContent => MaxTrackSizingFunction::MIN_CONTENT,
        CssGridTrackBreadth::MaxContent => MaxTrackSizingFunction::MAX_CONTENT,
        CssGridTrackBreadth::Length(pt) => MaxTrackSizingFunction::length(pt.raw().max(0.0)),
        CssGridTrackBreadth::Percent(pct) => MaxTrackSizingFunction::percent(pct / 100.0),
        CssGridTrackBreadth::Fr(fr) => MaxTrackSizingFunction::fr(fr.max(0.0)),
    }
}

fn to_taffy_track_size(sz: CssGridTrackSize) -> TrackSizingFunction {
    match sz {
        CssGridTrackSize::Single(CssGridTrackBreadth::Fr(fr)) => TrackSizingFunction {
            min: MinTrackSizingFunction::AUTO,
            max: MaxTrackSizingFunction::fr(fr.max(0.0)),
        },
        CssGridTrackSize::Single(b) => TrackSizingFunction {
            min: to_taffy_min_breadth(b),
            max: to_taffy_max_breadth(b),
        },
        CssGridTrackSize::MinMax(min_b, max_b) => TrackSizingFunction {
            min: to_taffy_min_breadth(min_b),
            max: to_taffy_max_breadth(max_b),
        },
    }
}

fn to_taffy_grid_entry(entry: &CssGridTrackEntry) -> GridTemplateComponent<String> {
    match entry {
        CssGridTrackEntry::Single(sz) => GridTemplateComponent::Single(to_taffy_track_size(*sz)),
        CssGridTrackEntry::Repeat(count, tracks) => {
            let rep_count = match count {
                CssGridRepeatCount::Count(n) => RepetitionCount::Count((*n).clamp(1, 1_000)),
                CssGridRepeatCount::AutoFill => RepetitionCount::AutoFill,
                CssGridRepeatCount::AutoFit => RepetitionCount::AutoFit,
            };
            GridTemplateComponent::Repeat(GridTemplateRepetition {
                count: rep_count,
                tracks: tracks.iter().copied().map(to_taffy_track_size).collect(),
                line_names: Vec::new(),
            })
        }
    }
}

fn to_taffy_grid_placement(p: CssGridLinePlacement) -> GridPlacement<String> {
    match p {
        CssGridLinePlacement::Auto => GridPlacement::Auto,
        CssGridLinePlacement::Line(n) => GridPlacement::from_line_index(n.clamp(-1_000, 1_000)),
        CssGridLinePlacement::Span(n) => GridPlacement::Span(n.clamp(1, 1_000)),
    }
}

#[allow(dead_code)]
fn _unused_radii_marker(_: CornerRadii) {}
