//! CSS Positioning (`position: relative | absolute | fixed`) and `z-index` stacking contexts.
//!
//! Supports:
//! - `position: relative` visual offsets `(top/right/bottom/left/inset)` preserving normal-flow space
//! - `position: absolute` out-of-flow placement relative to the nearest positioned ancestor's padding
//!   box (or the current page content area when no positioned ancestor exists), with shrink-to-fit
//!   sizing, `left+right` / `top+bottom` stretching, `margin: auto` centering, and nested absolutes
//! - `position: fixed` repeated on every non-blank page relative to the page area
//! - `z-index` stacking contexts (`< 0` behind normal flow, `auto`/`0` and `> 0` above normal flow,
//!   stably ordered by `(z_index, dom_order)`).

use charta_css::{BoxSizing, ComputedStyle, Position, Pt, SizeValue, ZIndex};
use parley::{FontContext as ParleyFontContext, LayoutContext};

use crate::accessibility::mark_fragments_as_artifact;
use crate::block::{
    BlockChild, BlockNode, layout_replaced_unpaginated, measure_replaced_intrinsic_widths,
    resolve_block_target_height, wrap_unpaginated_box,
};
use crate::inline::TextBrush;
use crate::media::resolve_replaced_content_size;
use crate::table::{
    layout_unpaginated_children, layout_unpaginated_table, measure_block_intrinsic_widths,
    measure_table_intrinsic_widths, translate_fragments,
};
use crate::taffy_layout::{layout_unpaginated_flex_grid, measure_flex_grid_intrinsic_widths};
use crate::{ArtifactKind, Fragment, FragmentKind, PageFragment, Rect, StructNodeId};

/// A balanced group of laid-out fragments participating in `z-index` stacking order.
#[derive(Debug, Clone)]
pub(crate) struct LayeredGroup {
    pub z_index: i32,
    pub dom_order: usize,
    pub fragments: Vec<Fragment>,
}

/// An out-of-flow `position: absolute` child queued until its containing block's final size is known.
#[derive(Debug, Clone)]
pub(crate) struct PendingAbsolute {
    pub child: BlockChild,
    pub static_x: Pt,
    pub static_y: Pt,
    pub dom_order: usize,
}

/// A `position: fixed` element captured during pagination and emitted onto every non-blank page.
#[derive(Debug, Clone)]
pub(crate) struct FixedElement {
    pub child: BlockChild,
    pub dom_order: usize,
}

/// Active positioned containing block pushed onto `Paginator::cb_stack` while laying out
/// a `position: relative` ancestor.
#[derive(Debug)]
pub(crate) struct ContainingBlockScope {
    pub page_idx: usize,
    pub padding_box_x: Pt,
    pub padding_box_y: Pt,
    pub padding_box_w: Pt,
    pub creates_stacking_context: bool,
    pub pending_absolutes: Vec<PendingAbsolute>,
    pub inner_layers: Vec<(usize, LayeredGroup)>,
}

/// Extra side-effects collected while laying out an out-of-flow positioned box.
#[derive(Debug, Default)]
pub(crate) struct PositionedOutputs {
    pub anchors: Vec<(String, Pt, Pt)>,
    pub explicit_links: Vec<(Rect, String, Option<StructNodeId>)>,
}

/// Extracts the [`ComputedStyle`] of a [`BlockChild`], if it is an element box.
#[must_use]
pub(crate) fn child_style(child: &BlockChild) -> Option<&ComputedStyle> {
    match child {
        BlockChild::Block(b) => Some(&b.style),
        BlockChild::FlexGrid(fg) => Some(&fg.style),
        BlockChild::Table(t) => Some(&t.style),
        BlockChild::Replaced(r) => Some(&r.style),
        BlockChild::RunningElement { .. } | BlockChild::Inline { .. } => None,
    }
}

/// Returns `true` if `style` creates a CSS stacking context for `z-index` containment.
#[must_use]
pub(crate) fn creates_stacking_context(style: &ComputedStyle) -> bool {
    let positioned = matches!(
        style.position,
        Position::Relative | Position::Absolute | Position::Fixed
    );
    (positioned && style.z_index != ZIndex::Auto)
        || style.opacity < 1.0
        || !style.transform.is_empty()
        || style.mix_blend_mode != charta_css::MixBlendMode::Normal
}

/// Computes the visual `(dx, dy)` offset for `position: relative` against containing-block size.
#[must_use]
pub(crate) fn resolve_relative_offset(style: &ComputedStyle, cb_w: Pt, cb_h: Pt) -> (f32, f32) {
    if style.position != Position::Relative {
        return (0.0, 0.0);
    }
    let dx = style
        .left
        .resolve(cb_w)
        .map(Pt::raw)
        .or_else(|| style.right.resolve(cb_w).map(|r| -r.raw()))
        .unwrap_or(0.0);
    let dy = style
        .top
        .resolve(cb_h)
        .map(Pt::raw)
        .or_else(|| style.bottom.resolve(cb_h).map(|b| -b.raw()))
        .unwrap_or(0.0);
    (dx, dy)
}

/// Resolves an explicit vertical `height` / `min-height` / `max-height` against containing-block height `cb_h`.
#[must_use]
fn resolve_vertical_size(
    sz: &SizeValue,
    cb_h: Pt,
    box_sizing: BoxSizing,
    v_chrome: f32,
) -> Option<f32> {
    let raw = sz.resolve(cb_h)?.raw();
    Some(match box_sizing {
        BoxSizing::BorderBox => raw.max(v_chrome),
        BoxSizing::ContentBox => raw + v_chrome,
    })
}

/// Lays out an out-of-flow `position: absolute` or `position: fixed` element against
/// containing block `cb` (in page-absolute coordinates) and static fallback `(static_x, static_y)`.
///
/// Returns `(effective_z_index, fragments, outputs)`.
#[allow(clippy::too_many_lines)]
pub(crate) fn layout_out_of_flow_box(
    child: &BlockChild,
    cb: Rect,
    static_x: Pt,
    static_y: Pt,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
) -> (i32, Vec<Fragment>, PositionedOutputs) {
    let Some(style) = child_style(child) else {
        return (0, Vec::new(), PositionedOutputs::default());
    };

    let z_index = match style.z_index {
        ZIndex::Auto => 0,
        ZIndex::Integer(z) => z,
    };

    let left = style.left.resolve(cb.width).map(Pt::raw);
    let right = style.right.resolve(cb.width).map(Pt::raw);
    let top = style.top.resolve(cb.height).map(Pt::raw);
    let bottom = style.bottom.resolve(cb.height).map(Pt::raw);

    let bw = style.borders.widths();
    let h_chrome = bw.horizontal().raw() + style.padding.horizontal().raw();
    let v_chrome = bw.vertical().raw() + style.padding.vertical().raw();
    let margin_h = style.margin.horizontal().raw();
    let margin_v = style.margin.vertical().raw();

    // 1. Resolve horizontal border-box width per CSS 2.1 §10.3.7.
    let mut border_box_w = if let Some(spec_w) = style.width.resolve(cb.width) {
        match style.box_sizing {
            BoxSizing::BorderBox => spec_w.raw().max(1.0),
            BoxSizing::ContentBox => (spec_w.raw() + h_chrome).max(1.0),
        }
    } else if let (Some(l), Some(r)) = (left, right) {
        (cb.width.raw() - l - r - margin_h).max(1.0)
    } else {
        // Shrink-to-fit width using intrinsic content measurements.
        let (min_outer, max_outer) = match child {
            BlockChild::Block(b) => measure_block_intrinsic_widths(b, font_cx, layout_cx),
            BlockChild::Table(t) => measure_table_intrinsic_widths(t, font_cx, layout_cx),
            BlockChild::FlexGrid(fg) => measure_flex_grid_intrinsic_widths(fg, font_cx, layout_cx),
            BlockChild::Replaced(r) => measure_replaced_intrinsic_widths(r),
            BlockChild::RunningElement { .. } | BlockChild::Inline { .. } => (0.0, 0.0),
        };
        let min_border = (min_outer - margin_h).max(1.0);
        let max_border = (max_outer - margin_h).max(min_border);
        let avail = match (left, right) {
            (Some(l), None) => cb.width.raw() - l - margin_h,
            (None, Some(r)) => cb.width.raw() - r - margin_h,
            _ => cb.width.raw() - margin_h,
        }
        .max(1.0);
        max_border.min(avail).max(min_border).max(1.0)
    };

    if let Some(min_w) = style.min_width.resolve(cb.width) {
        let floor = match style.box_sizing {
            BoxSizing::BorderBox => min_w.raw(),
            BoxSizing::ContentBox => min_w.raw() + h_chrome,
        };
        border_box_w = border_box_w.max(floor.max(1.0));
    }
    if let Some(max_w) = style.max_width.resolve(cb.width) {
        let cap = match style.box_sizing {
            BoxSizing::BorderBox => max_w.raw(),
            BoxSizing::ContentBox => max_w.raw() + h_chrome,
        };
        border_box_w = border_box_w.min(cap.max(1.0));
    }

    // 2. Resolve horizontal border-box X coordinate.
    let border_box_x = if let (Some(l), Some(r)) = (left, right) {
        if style.margin_left_auto && style.margin_right_auto {
            cb.x.raw() + l + ((cb.width.raw() - l - r - border_box_w) * 0.5)
        } else if style.margin_left_auto {
            cb.x.raw() + cb.width.raw() - r - style.margin.right.raw() - border_box_w
        } else {
            cb.x.raw() + l + style.margin.left.raw()
        }
    } else if let Some(l) = left {
        cb.x.raw() + l + style.margin.left.raw()
    } else if let Some(r) = right {
        cb.x.raw() + cb.width.raw() - r - style.margin.right.raw() - border_box_w
    } else {
        static_x.raw() + style.margin.left.raw()
    };

    // 3. Lay out the child unpaginated at `(border_box_x, 0)` with exact border-box width.
    let mut outputs = PositionedOutputs::default();
    let (natural_h, mut frags) = match child {
        BlockChild::Block(block) => layout_positioned_block(
            block,
            Pt(border_box_x),
            Pt(border_box_w),
            cb.height,
            top,
            bottom,
            font_cx,
            layout_cx,
            &mut outputs,
        ),
        BlockChild::Table(table) => {
            let mut stripped = table.clone();
            stripped.style.margin.left = Pt::ZERO;
            stripped.style.margin.right = Pt::ZERO;
            stripped.style.margin_left_auto = false;
            stripped.style.margin_right_auto = false;
            stripped.style.width = SizeValue::Length(Pt(border_box_w));
            stripped.style.box_sizing = BoxSizing::BorderBox;
            layout_unpaginated_table(
                &stripped,
                Pt(border_box_x),
                Pt(border_box_w),
                font_cx,
                layout_cx,
            )
        }
        BlockChild::FlexGrid(fg) => {
            let mut stripped = (**fg).clone();
            stripped.style.margin.left = Pt::ZERO;
            stripped.style.margin.right = Pt::ZERO;
            stripped.style.margin_left_auto = false;
            stripped.style.margin_right_auto = false;
            stripped.style.width = SizeValue::Length(Pt(border_box_w));
            stripped.style.box_sizing = BoxSizing::BorderBox;
            if let Some(h) =
                resolve_vertical_size(&style.height, cb.height, style.box_sizing, v_chrome)
            {
                stripped.style.height = SizeValue::Length(Pt(h));
            } else if let (Some(t), Some(b)) = (top, bottom) {
                let stretched = (cb.height.raw() - t - b - margin_v).max(v_chrome);
                stripped.style.height = SizeValue::Length(Pt(stretched));
            }
            layout_unpaginated_flex_grid(
                &stripped,
                Pt(border_box_x),
                Pt(border_box_w),
                font_cx,
                layout_cx,
            )
        }
        BlockChild::Replaced(rep) => {
            let mut stripped = rep.clone();
            stripped.style.margin.left = Pt::ZERO;
            stripped.style.margin.right = Pt::ZERO;
            stripped.style.margin_left_auto = false;
            stripped.style.margin_right_auto = false;
            let avail_w = Pt((border_box_w - h_chrome).max(1.0));
            let explicit_h =
                resolve_vertical_size(&style.height, cb.height, style.box_sizing, v_chrome)
                    .map(|h| Pt((h - v_chrome).max(1.0)));
            let (cw, ch) = resolve_replaced_content_size(rep, avail_w, explicit_h);
            stripped.style.width = SizeValue::Length(cw);
            stripped.style.height = SizeValue::Length(ch);
            stripped.style.box_sizing = BoxSizing::ContentBox;
            let (rh, rfrags) =
                layout_replaced_unpaginated(&stripped, Pt(border_box_x), Pt(border_box_w));
            if let Some(id) = &rep.id {
                outputs
                    .anchors
                    .push((id.clone(), Pt(border_box_x), Pt::ZERO));
            }
            if let Some(href) = &rep.link_href
                && let Some(first_frag) = rfrags.iter().find(|f| {
                    matches!(
                        f.kind,
                        FragmentKind::Image { .. } | FragmentKind::Box { .. }
                    )
                })
            {
                outputs
                    .explicit_links
                    .push((first_frag.rect, href.clone(), rep.link_struct_node));
            }
            (rh, rfrags)
        }
        BlockChild::RunningElement { .. } | BlockChild::Inline { .. } => (0.0, Vec::new()),
    };

    // 4. Resolve final border-box height per CSS 2.1 §10.6.4.
    let mut border_box_h = if let Some(h) =
        resolve_vertical_size(&style.height, cb.height, style.box_sizing, v_chrome)
    {
        h
    } else if let (Some(t), Some(b)) = (top, bottom) {
        (cb.height.raw() - t - b - margin_v).max(0.0)
    } else {
        natural_h
    };
    if let Some(min_h) =
        resolve_vertical_size(&style.min_height, cb.height, style.box_sizing, v_chrome)
    {
        border_box_h = border_box_h.max(min_h);
    }
    if let Some(max_h) =
        resolve_vertical_size(&style.max_height, cb.height, style.box_sizing, v_chrome)
    {
        border_box_h = border_box_h.min(max_h);
    }
    border_box_h = border_box_h.max(0.0);

    // 5. Resolve vertical border-box Y coordinate.
    let border_box_y = if let (Some(t), Some(b)) = (top, bottom) {
        if style.margin_top_auto && style.margin_bottom_auto {
            cb.y.raw() + t + ((cb.height.raw() - t - b - border_box_h) * 0.5)
        } else if style.margin_top_auto {
            cb.y.raw() + cb.height.raw() - b - style.margin.bottom.raw() - border_box_h
        } else {
            cb.y.raw() + t + style.margin.top.raw()
        }
    } else if let Some(t) = top {
        cb.y.raw() + t + style.margin.top.raw()
    } else if let Some(b) = bottom {
        cb.y.raw() + cb.height.raw() - b - style.margin.bottom.raw() - border_box_h
    } else {
        static_y.raw() + style.margin.top.raw()
    };

    // 6. Translate all fragments and recorded anchors/links to `(border_box_x, border_box_y)`.
    translate_fragments(&mut frags, 0.0, border_box_y);
    for (_, _, ay) in &mut outputs.anchors {
        *ay = Pt(ay.raw() + border_box_y);
    }
    for (rect, _, _) in &mut outputs.explicit_links {
        rect.y = Pt(rect.y.raw() + border_box_y);
    }

    (z_index, frags, outputs)
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn layout_positioned_block(
    block: &BlockNode,
    border_box_x: Pt,
    border_box_w: Pt,
    cb_h: Pt,
    top: Option<f32>,
    bottom: Option<f32>,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
    outputs: &mut PositionedOutputs,
) -> (f32, Vec<Fragment>) {
    let style = &block.style;
    let bw = style.borders.widths();
    let top_chrome = bw.top.raw() + style.padding.top.raw();
    let bottom_chrome = bw.bottom.raw() + style.padding.bottom.raw();
    let v_chrome = top_chrome + bottom_chrome;

    let content_x = Pt(border_box_x.raw() + bw.left.raw() + style.padding.left.raw());
    let content_w = Pt((border_box_w.raw()
        - bw.horizontal().raw()
        - style.padding.horizontal().raw())
    .max(1.0));

    if let Some(id) = &block.id {
        outputs.anchors.push((id.clone(), border_box_x, Pt::ZERO));
    }

    // Separate normal-flow children from nested `position: absolute` children so nested
    // absolutes resolve against this positioned block's own padding box!
    let mut normal_children: Vec<BlockChild> = Vec::with_capacity(block.children.len());
    let mut nested_absolutes: Vec<(usize, BlockChild)> = Vec::new();
    for (idx, ch) in block.children.iter().enumerate() {
        if child_style(ch).is_some_and(|s| s.position == Position::Absolute) {
            nested_absolutes.push((idx, ch.clone()));
        } else if child_style(ch).is_some_and(|s| s.position == Position::Fixed) {
            // Nested fixed elements are handled at document level.
        } else {
            normal_children.push(ch.clone());
        }
    }

    let (inner_h, mut inner_frags) = if block.is_hr {
        (1.0, Vec::new())
    } else {
        layout_unpaginated_children(&normal_children, content_x, content_w, font_cx, layout_cx)
    };

    let natural_h = top_chrome + inner_h + bottom_chrome;
    let mut box_h =
        if let Some(h) = resolve_vertical_size(&style.height, cb_h, style.box_sizing, v_chrome) {
            h
        } else if let (Some(t), Some(b)) = (top, bottom) {
            (cb_h.raw() - t - b - style.margin.vertical().raw()).max(v_chrome)
        } else {
            resolve_block_target_height(style, natural_h, v_chrome)
        };
    if let Some(min_h) = resolve_vertical_size(&style.min_height, cb_h, style.box_sizing, v_chrome)
    {
        box_h = box_h.max(min_h);
    }
    if let Some(max_h) = resolve_vertical_size(&style.max_height, cb_h, style.box_sizing, v_chrome)
    {
        box_h = box_h.min(max_h);
    }
    box_h = box_h.max(0.0);

    translate_fragments(&mut inner_frags, 0.0, top_chrome);

    // Resolve any nested `position: absolute` children against this block's padding box.
    if !nested_absolutes.is_empty() {
        let padding_box = Rect {
            x: Pt(border_box_x.raw() + bw.left.raw()),
            y: bw.top,
            width: Pt((border_box_w.raw() - bw.horizontal().raw()).max(0.0)),
            height: Pt((box_h - bw.vertical().raw()).max(0.0)),
        };
        let mut neg_layers: Vec<LayeredGroup> = Vec::new();
        let mut pos_layers: Vec<LayeredGroup> = Vec::new();
        for (dom_order, abs_child) in nested_absolutes {
            let (z, abs_frags, abs_out) = layout_out_of_flow_box(
                &abs_child,
                padding_box,
                content_x,
                Pt(top_chrome),
                font_cx,
                layout_cx,
            );
            outputs.anchors.extend(abs_out.anchors);
            outputs.explicit_links.extend(abs_out.explicit_links);
            let grp = LayeredGroup {
                z_index: z,
                dom_order,
                fragments: abs_frags,
            };
            if z < 0 {
                neg_layers.push(grp);
            } else {
                pos_layers.push(grp);
            }
        }
        neg_layers.sort_by_key(|g| (g.z_index, g.dom_order));
        pos_layers.sort_by_key(|g| (g.z_index, g.dom_order));
        let mut combined = Vec::new();
        for g in neg_layers {
            combined.extend(g.fragments);
        }
        combined.extend(inner_frags);
        for g in pos_layers {
            combined.extend(g.fragments);
        }
        inner_frags = combined;
    }

    let box_rect = Rect {
        x: border_box_x,
        y: Pt::ZERO,
        width: border_box_w,
        height: Pt(box_h),
    };
    let mut out = Vec::new();
    wrap_unpaginated_box(
        box_rect,
        style,
        &block.background_layers,
        inner_frags,
        &mut out,
    );
    (box_h, out)
}

/// Emits all captured `position: fixed` elements onto every non-blank page into `page_layers`.
pub(crate) fn emit_fixed_elements(
    pages: &[PageFragment],
    fixed_elements: &[FixedElement],
    page_layers: &mut [Vec<LayeredGroup>],
    explicit_links: &mut Vec<(usize, Rect, String, Option<StructNodeId>)>,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
) {
    if fixed_elements.is_empty() || pages.is_empty() {
        return;
    }

    let mut rendered_first = false;
    for (page_idx, page) in pages.iter().enumerate() {
        if page.is_blank && pages.len() > 1 {
            continue;
        }
        let cb = Rect {
            x: page.style.margin.left,
            y: page.style.margin.top,
            width: page.style.content_width(),
            height: page.style.content_height(),
        };
        for fixed in fixed_elements {
            let (z_index, mut frags, outputs) =
                layout_out_of_flow_box(&fixed.child, cb, cb.x, cb.y, font_cx, layout_cx);
            // On repeated pages after the first, tag fixed fragments as pagination artifacts for PDF/UA.
            if rendered_first {
                mark_fragments_as_artifact(&mut frags, ArtifactKind::PaginationOther);
            }
            for (rect, href, sn) in outputs.explicit_links {
                explicit_links.push((page_idx, rect, href, sn));
            }
            if let Some(slot) = page_layers.get_mut(page_idx) {
                slot.push(LayeredGroup {
                    z_index,
                    dom_order: fixed.dom_order,
                    fragments: frags,
                });
            }
        }
        rendered_first = true;
    }
}

/// Composites per-page `z-index` layers around normal-flow fragments in CSS 2.1 Appendix E order:
/// 1. Negative `z-index` layers (sorted by `(z_index, dom_order)`)
/// 2. Normal-flow `page.fragments`
/// 3. Non-negative `z-index` layers (sorted by `(z_index, dom_order)`).
pub(crate) fn composite_page_layers(
    pages: &mut [PageFragment],
    mut page_layers: Vec<Vec<LayeredGroup>>,
) {
    for (page, layers) in pages.iter_mut().zip(page_layers.iter_mut()) {
        if layers.is_empty() {
            continue;
        }
        let mut neg: Vec<LayeredGroup> = Vec::new();
        let mut pos: Vec<LayeredGroup> = Vec::new();
        for grp in layers.drain(..) {
            if grp.z_index < 0 {
                neg.push(grp);
            } else {
                pos.push(grp);
            }
        }
        neg.sort_by_key(|g| (g.z_index, g.dom_order));
        pos.sort_by_key(|g| (g.z_index, g.dom_order));

        let normal = std::mem::take(&mut page.fragments);
        let extra_cap: usize = neg
            .iter()
            .chain(pos.iter())
            .map(|g| g.fragments.len())
            .sum();
        let mut combined = Vec::with_capacity(normal.len() + extra_cap);
        for g in neg {
            combined.extend(g.fragments);
        }
        combined.extend(normal);
        for g in pos {
            combined.extend(g.fragments);
        }
        page.fragments = combined;
    }
}
