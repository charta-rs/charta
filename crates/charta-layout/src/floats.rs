//! CSS Floats (`float: left | right`) and `clear: left | right | both` geometry manager.
//!
//! Tracks active floated boxes on the current page in page-content-relative Y coordinates
//! and page-absolute X coordinates, providing:
//! - CSS 2.1 §9.5.1 float placement (stacking side-by-side when space permits, dropping below
//!   obstructing floats otherwise, never placing above an earlier float's top edge)
//! - `clear: left | right | both` vertical clearance queries
//! - Available horizontal band queries `(band_x, band_w)` for variable-width line wrapping
//!   around left and right floats.

use charta_css::{BoxSizing, ClearMode, FloatMode, Pt, SizeValue};
use parley::{FontContext as ParleyFontContext, LayoutContext};

use crate::block::{
    BlockChild, layout_replaced_unpaginated, measure_replaced_intrinsic_widths,
    resolve_block_target_height, wrap_unpaginated_box,
};
use crate::inline::TextBrush;
use crate::media::resolve_replaced_content_size;
use crate::positioned::{PositionedOutputs, child_style};
use crate::table::{
    layout_unpaginated_children, layout_unpaginated_table, measure_block_intrinsic_widths,
    measure_table_intrinsic_widths, translate_fragments,
};
use crate::taffy_layout::{layout_unpaginated_flex_grid, measure_flex_grid_intrinsic_widths};
use crate::{Fragment, FragmentKind, Rect};

/// Side to which a CSS float is attached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FloatSide {
    Left,
    Right,
}

/// Margin-box footprint of an active float on the current page.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ActiveFloat {
    pub side: FloatSide,
    /// Left edge of the float's margin box (page-absolute X).
    pub x_left: f32,
    /// Right edge of the float's margin box (page-absolute X).
    pub x_right: f32,
    /// Top edge of the float's margin box (relative to page content top, i.e. `cursor_y` space).
    pub y_top: f32,
    /// Bottom edge of the float's margin box (relative to page content top).
    pub y_bottom: f32,
}

/// Active float region tracker for the current page.
#[derive(Debug, Default, Clone)]
pub(crate) struct FloatSpace {
    floats: Vec<ActiveFloat>,
    /// Highest `y_top` of any float placed so far on this page (CSS 2.1 §9.5.1 rule 5).
    last_float_top: f32,
}

impl FloatSpace {
    /// Clears all active floats (called when advancing to a new page).
    pub(crate) fn clear_all(&mut self) {
        self.floats.clear();
        self.last_float_top = 0.0;
    }

    /// Returns `true` if no floats are active on the current page.
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.floats.is_empty()
    }

    /// Returns the maximum bottom Y of all active floats (or `0.0` if none).
    #[must_use]
    pub(crate) fn max_bottom(&self) -> f32 {
        self.floats
            .iter()
            .map(|f| f.y_bottom)
            .fold(0.0_f32, f32::max)
    }

    /// Returns `true` if any active float extends below `y`.
    #[must_use]
    pub(crate) fn has_active_below(&self, y: f32) -> bool {
        self.floats.iter().any(|f| f.y_bottom > y + 0.05)
    }

    /// Computes the minimum Y >= `current_y` that clears all floats matching `clear`.
    #[must_use]
    pub(crate) fn clear_y(&self, clear: ClearMode, current_y: f32) -> f32 {
        if clear == ClearMode::None || self.floats.is_empty() {
            return current_y;
        }
        let mut target = current_y;
        for f in &self.floats {
            let matches = match clear {
                ClearMode::None => false,
                ClearMode::Left => f.side == FloatSide::Left,
                ClearMode::Right => f.side == FloatSide::Right,
                ClearMode::Both => true,
            };
            if matches && f.y_bottom > target {
                target = f.y_bottom;
            }
        }
        target
    }

    /// Computes the available horizontal `(band_x, band_width)` inside `[container_x, container_x + container_w]`
    /// across the vertical interval `[y_top, y_bottom)`.
    #[must_use]
    pub(crate) fn available_band(
        &self,
        y_top: f32,
        y_bottom: f32,
        container_x: f32,
        container_w: f32,
    ) -> (f32, f32) {
        let mut left = container_x;
        let mut right = container_x + container_w;
        let probe_bottom = y_bottom.max(y_top + 0.1);
        for f in &self.floats {
            if f.y_bottom > y_top + 0.05 && f.y_top < probe_bottom - 0.05 {
                match f.side {
                    FloatSide::Left => left = left.max(f.x_right),
                    FloatSide::Right => right = right.min(f.x_left),
                }
            }
        }
        (left, (right - left).max(0.0))
    }

    /// Returns the smallest `y_bottom > y` among active floats overlapping `y` (to step down
    /// past the shortest obstructing float when a line or float cannot fit).
    #[must_use]
    pub(crate) fn next_drop_y(&self, y: f32) -> Option<f32> {
        self.floats
            .iter()
            .filter(|f| f.y_bottom > y + 0.05 && f.y_top <= y + 0.05)
            .map(|f| f.y_bottom)
            .reduce(f32::min)
    }

    /// Finds the highest `(placed_x, placed_y)` at or below `start_y` where a float of margin-box
    /// `(width, height)` fits without overlapping existing floats.
    #[must_use]
    pub(crate) fn find_placement(
        &self,
        side: FloatSide,
        start_y: f32,
        width: f32,
        height: f32,
        container_x: f32,
        container_w: f32,
    ) -> (f32, f32) {
        let mut y = start_y.max(self.last_float_top);
        let probe_h = height.max(1.0);

        loop {
            let (band_x, band_w) = self.available_band(y, y + probe_h, container_x, container_w);
            let fits = band_w + 0.1 >= width;
            let no_active = (band_w - container_w).abs() < 0.05;
            if fits || no_active {
                let x = match side {
                    FloatSide::Left => band_x,
                    FloatSide::Right => (band_x + band_w - width).max(container_x),
                };
                return (x, y);
            }
            // Step down to the lowest overlapping float's bottom edge.
            let next_y = self
                .floats
                .iter()
                .filter(|f| f.y_bottom > y + 0.05 && f.y_top < y + probe_h - 0.05)
                .map(|f| f.y_bottom)
                .reduce(f32::min);
            match next_y {
                Some(ny) if ny > y + 0.01 => y = ny,
                _ => {
                    let x = match side {
                        FloatSide::Left => container_x,
                        FloatSide::Right => (container_x + container_w - width).max(container_x),
                    };
                    return (x, y);
                }
            }
        }
    }

    /// Commits a placed float into this page's float space.
    pub(crate) fn record(&mut self, float_box: ActiveFloat) {
        self.last_float_top = self.last_float_top.max(float_box.y_top);
        self.floats.push(float_box);
    }
}

/// Laid-out unpaginated float box ready to be placed onto a page.
pub(crate) struct LaidOutFloat {
    pub side: FloatSide,
    pub margin_box_w: f32,
    pub margin_box_h: f32,
    pub margin_left: f32,
    pub margin_top: f32,
    pub fragments: Vec<Fragment>,
    pub outputs: PositionedOutputs,
}

/// Resolves shrink-to-fit / explicit width and lays out a `float: left | right` element
/// unpaginated at `(0, 0)` (relative to its border-box origin).
#[allow(clippy::too_many_lines)]
pub(crate) fn layout_float_box(
    child: &BlockChild,
    container_w: Pt,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
) -> Option<LaidOutFloat> {
    let style = child_style(child)?;
    let side = match style.float_mode {
        FloatMode::Left => FloatSide::Left,
        FloatMode::Right => FloatSide::Right,
        FloatMode::None | FloatMode::Footnote => return None,
    };

    let bw = style.borders.widths();
    let h_chrome = bw.horizontal().raw() + style.padding.horizontal().raw();
    let v_chrome = bw.vertical().raw() + style.padding.vertical().raw();
    let margin_h = style.margin.horizontal().raw();
    let margin_v = style.margin.vertical().raw();
    let avail_border_w = (container_w.raw() - margin_h).max(1.0);

    let mut border_box_w = if let Some(spec_w) = style.width.resolve(container_w) {
        match style.box_sizing {
            BoxSizing::BorderBox => spec_w.raw().max(1.0),
            BoxSizing::ContentBox => (spec_w.raw() + h_chrome).max(1.0),
        }
    } else {
        let (min_outer, max_outer) = match child {
            BlockChild::Block(b) => measure_block_intrinsic_widths(b, font_cx, layout_cx),
            BlockChild::Table(t) => measure_table_intrinsic_widths(t, font_cx, layout_cx),
            BlockChild::FlexGrid(fg) => measure_flex_grid_intrinsic_widths(fg, font_cx, layout_cx),
            BlockChild::Replaced(r) => measure_replaced_intrinsic_widths(r),
            BlockChild::RunningElement { .. } | BlockChild::Inline { .. } => (0.0, 0.0),
        };
        let min_border = (min_outer - margin_h).max(1.0);
        let max_border = (max_outer - margin_h).max(min_border);
        max_border.min(avail_border_w).max(min_border).max(1.0)
    };

    if let Some(min_w) = style.min_width.resolve(container_w) {
        let floor = match style.box_sizing {
            BoxSizing::BorderBox => min_w.raw(),
            BoxSizing::ContentBox => min_w.raw() + h_chrome,
        };
        border_box_w = border_box_w.max(floor.max(1.0));
    }
    if let Some(max_w) = style.max_width.resolve(container_w) {
        let cap = match style.box_sizing {
            BoxSizing::BorderBox => max_w.raw(),
            BoxSizing::ContentBox => max_w.raw() + h_chrome,
        };
        border_box_w = border_box_w.min(cap.max(1.0));
    }

    let mut outputs = PositionedOutputs::default();
    let (border_box_h, frags) = match child {
        BlockChild::Block(block) => {
            let content_x = Pt(bw.left.raw() + style.padding.left.raw());
            let content_w = Pt((border_box_w - h_chrome).max(1.0));
            let top_chrome = bw.top.raw() + style.padding.top.raw();
            if let Some(id) = &block.id {
                outputs.anchors.push((id.clone(), Pt::ZERO, Pt::ZERO));
            }
            let (inner_h, mut inner_frags) = if block.is_hr {
                (1.0, Vec::new())
            } else {
                layout_unpaginated_children(
                    &block.children,
                    content_x,
                    content_w,
                    font_cx,
                    layout_cx,
                )
            };
            let natural_h = v_chrome + inner_h;
            let box_h = resolve_block_target_height(style, natural_h, v_chrome);
            translate_fragments(&mut inner_frags, 0.0, top_chrome);
            let box_rect = Rect {
                x: Pt::ZERO,
                y: Pt::ZERO,
                width: Pt(border_box_w),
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
        BlockChild::Replaced(rep) => {
            let mut stripped = rep.clone();
            stripped.style.margin.left = Pt::ZERO;
            stripped.style.margin.right = Pt::ZERO;
            stripped.style.margin_left_auto = false;
            stripped.style.margin_right_auto = false;
            let avail_w = Pt((border_box_w - h_chrome).max(1.0));
            let (cw, ch) = resolve_replaced_content_size(rep, avail_w, None);
            stripped.style.width = SizeValue::Length(cw);
            stripped.style.height = SizeValue::Length(ch);
            stripped.style.box_sizing = BoxSizing::ContentBox;
            let (rh, rfrags) = layout_replaced_unpaginated(&stripped, Pt::ZERO, Pt(border_box_w));
            if let Some(id) = &rep.id {
                outputs.anchors.push((id.clone(), Pt::ZERO, Pt::ZERO));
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
        BlockChild::Table(table) => {
            let mut stripped = table.clone();
            stripped.style.margin.left = Pt::ZERO;
            stripped.style.margin.right = Pt::ZERO;
            stripped.style.margin_left_auto = false;
            stripped.style.margin_right_auto = false;
            stripped.style.width = SizeValue::Length(Pt(border_box_w));
            stripped.style.box_sizing = BoxSizing::BorderBox;
            layout_unpaginated_table(&stripped, Pt::ZERO, Pt(border_box_w), font_cx, layout_cx)
        }
        BlockChild::FlexGrid(fg) => {
            let mut stripped = (**fg).clone();
            stripped.style.margin.left = Pt::ZERO;
            stripped.style.margin.right = Pt::ZERO;
            stripped.style.margin_left_auto = false;
            stripped.style.margin_right_auto = false;
            stripped.style.width = SizeValue::Length(Pt(border_box_w));
            stripped.style.box_sizing = BoxSizing::BorderBox;
            layout_unpaginated_flex_grid(&stripped, Pt::ZERO, Pt(border_box_w), font_cx, layout_cx)
        }
        BlockChild::RunningElement { .. } | BlockChild::Inline { .. } => return None,
    };

    Some(LaidOutFloat {
        side,
        margin_box_w: border_box_w + margin_h,
        margin_box_h: border_box_h + margin_v,
        margin_left: style.margin.left.raw(),
        margin_top: style.margin.top.raw(),
        fragments: frags,
        outputs,
    })
}
