//! CSS Multi-column Layout Level 1 pagination engine.
//!
//! Computes used column count/width per W3C §3.4, partitions children around
//! `column-span: all` elements, balances columns for `column-fill: balance`
//! (including final bands and pre-span bands), respects RTL column ordering,
//! fragments across page breaks using a virtual-column [`Paginator`], and
//! emits vertical `column-rule` fragments centered in occupied column gaps.

use charta_css::{
    BorderSide, Borders, Color, ColumnCount, ColumnFill, ColumnSpan, ColumnWidth, ComputedStyle,
    CornerRadii, Direction, Edges, PageSize, PageStyle, Pt,
};
use parley::{FontContext as ParleyFontContext, LayoutContext};

use crate::block::{BlockChild, Paginator};
use crate::inline::TextBrush;
use crate::positioned::child_style;
use crate::table::translate_fragments;
use crate::{
    ArtifactKind, Fragment, FragmentKind, FragmentTag, LayoutError, PageFragment, Rect,
    WorkerFontSync,
};

/// Maximum number of columns allowed per container to bound layout cost and page budgets.
const MAX_COLUMN_COUNT: usize = 64;

/// Maximum binary-search iterations when balancing columns (`column-fill: balance`).
const BALANCE_MAX_ITERS: usize = 12;

/// Minimum height considered usable before advancing to the next page for a new column band.
const MIN_BAND_HEIGHT: f32 = 12.0;

/// Resolved geometry for a multi-column container.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColumnGeometry {
    pub count: usize,
    pub column_width: f32,
    pub column_gap: f32,
}

/// Schedule controlling virtual column page heights inside a column [`Paginator`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct ColumnHeightSchedule {
    pub cols_per_band: usize,
    pub first_band_h: f32,
    pub rest_band_h: f32,
    /// Optional height override starting at virtual column index `col_idx` (for balancing the final band).
    pub override_from: Option<(usize, f32)>,
}

impl ColumnHeightSchedule {
    #[must_use]
    pub(crate) fn height_for(self, virtual_col_idx: usize) -> f32 {
        if let Some((start_idx, override_h)) = self.override_from
            && virtual_col_idx >= start_idx
        {
            return override_h.max(1.0);
        }
        let raw = if virtual_col_idx < self.cols_per_band {
            self.first_band_h
        } else {
            self.rest_band_h
        };
        raw.max(1.0)
    }
}

/// Returns `true` when `style` establishes a CSS multi-column container.
#[must_use]
pub fn is_multicol(style: &ComputedStyle) -> bool {
    matches!(style.column_count, ColumnCount::Count(_))
        || matches!(style.column_width, ColumnWidth::Length(_))
}

/// Computes `(used_column_count, used_column_width, column_gap)` per CSS Multi-column Layout Level 1 §3.4.
#[must_use]
pub fn resolve_column_geometry(style: &ComputedStyle, available_width: Pt) -> ColumnGeometry {
    let avail = available_width.raw().max(1.0);
    let gap = style
        .column_gap
        .resolve(available_width)
        .map_or(0.0, |p| p.raw().max(0.0));

    let raw_count = match (style.column_count, style.column_width) {
        (ColumnCount::Auto, ColumnWidth::Auto) => 1_usize,
        (ColumnCount::Auto, ColumnWidth::Length(w)) => {
            let cw = w.raw();
            if cw <= 0.0 {
                1
            } else {
                (((avail + gap) / (cw + gap)).floor().max(1.0)) as usize
            }
        }
        (ColumnCount::Count(n), ColumnWidth::Auto) => usize::from(n.max(1)),
        (ColumnCount::Count(n), ColumnWidth::Length(w)) => {
            let cw = w.raw();
            let by_width = if cw <= 0.0 {
                usize::from(n.max(1))
            } else {
                (((avail + gap) / (cw + gap)).floor().max(1.0)) as usize
            };
            usize::from(n.max(1)).min(by_width).max(1)
        }
    };
    let count = raw_count.clamp(1, MAX_COLUMN_COUNT);

    let count_f = count as f32;
    let used_width = (((avail + gap) / count_f) - gap).max(1.0);

    ColumnGeometry {
        count,
        column_width: used_width,
        column_gap: gap,
    }
}

/// Returns the left X coordinate (in PDF points) of column slot `slot` (`0..geom.count`).
#[must_use]
pub fn column_slot_x(
    container_x: Pt,
    container_width: Pt,
    geom: ColumnGeometry,
    slot: usize,
    is_rtl: bool,
) -> Pt {
    let stride = geom.column_width + geom.column_gap;
    if is_rtl {
        Pt(container_x.raw() + container_width.raw() - geom.column_width - stride * slot as f32)
    } else {
        Pt(container_x.raw() + stride * slot as f32)
    }
}

/// A contiguous run of children inside a multi-column container, split at `column-span: all`.
enum MulticolSegment<'a> {
    Columns(&'a [BlockChild]),
    SpanAll(&'a BlockChild),
}

fn partition_segments(children: &[BlockChild]) -> Vec<MulticolSegment<'_>> {
    let mut segments = Vec::new();
    let mut run_start = 0_usize;

    for (idx, child) in children.iter().enumerate() {
        let is_span_all = child_style(child).is_some_and(|s| s.column_span == ColumnSpan::All);
        if is_span_all {
            if run_start < idx {
                segments.push(MulticolSegment::Columns(&children[run_start..idx]));
            }
            segments.push(MulticolSegment::SpanAll(child));
            run_start = idx + 1;
        }
    }
    if run_start < children.len() {
        segments.push(MulticolSegment::Columns(&children[run_start..]));
    }
    segments
}

struct VirtualColumnResult {
    pages: Vec<PageFragment>,
    col_heights: Vec<f32>,
    anchors: Vec<crate::NamedAnchor>,
    bookmarks: Vec<crate::BookmarkItem>,
    explicit_links: Vec<(usize, Rect, String, Option<crate::StructNodeId>)>,
    page_layers: Vec<Vec<crate::positioned::LayeredGroup>>,
}

#[allow(clippy::too_many_arguments)]
fn run_virtual_columns(
    segment: &[BlockChild],
    col_width: f32,
    schedule: ColumnHeightSchedule,
    max_virtual_cols: usize,
    style_tree: &charta_css::StyleTree,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
    worker_sync: WorkerFontSync,
) -> Result<VirtualColumnResult, LayoutError> {
    let initial_h = schedule.height_for(0);
    let page_style = PageStyle {
        size: PageSize {
            width: Pt(col_width.max(1.0)),
            height: Pt(initial_h),
        },
        margin: Edges::default(),
    };

    let mut col_pag = Paginator::new_for_columns(
        style_tree,
        page_style,
        schedule,
        max_virtual_cols.max(1),
        font_cx,
        worker_sync,
    );
    std::mem::swap(&mut col_pag.layout_cx, layout_cx);
    let res = col_pag.layout_children_pub(segment, Pt::ZERO, Pt(col_width.max(1.0)), false);
    std::mem::swap(&mut col_pag.layout_cx, layout_cx);
    res?;

    col_pag.flush_page_footnotes();
    let final_h = col_pag.cursor_y.raw().max(0.0);
    let mut col_heights = col_pag.recorded_col_heights;
    col_heights.push(final_h);
    // Ensure one height entry per virtual page.
    while col_heights.len() < col_pag.pages.len() {
        col_heights.push(0.0);
    }

    Ok(VirtualColumnResult {
        pages: col_pag.pages,
        col_heights,
        anchors: col_pag.anchors,
        bookmarks: col_pag.bookmarks,
        explicit_links: col_pag.explicit_links,
        page_layers: col_pag.page_layers,
    })
}

fn used_band_height(result: &VirtualColumnResult, range: std::ops::Range<usize>) -> f32 {
    let mut max_h = 0.0_f32;
    for idx in range {
        if let Some(&h) = result.col_heights.get(idx) {
            max_h = max_h.max(h);
        }
        if let Some(page) = result.pages.get(idx) {
            for frag in &page.fragments {
                let bottom = frag.rect.y.raw() + frag.rect.height.raw();
                if bottom.is_finite() {
                    max_h = max_h.max(bottom);
                }
            }
        }
    }
    max_h
}

fn emit_column_rule(
    fragments: &mut Vec<Fragment>,
    rule: BorderSide,
    rule_cmyk: Option<charta_css::CmykColor>,
    gap_center_x: f32,
    band_top_y: Pt,
    band_height: f32,
) {
    let rule_w = rule.effective_width().raw();
    if rule_w <= 0.0 || band_height <= 0.0 || rule.color.a == 0 {
        return;
    }
    let rule_x = gap_center_x - rule_w * 0.5;
    if let Some(cmyk) = rule_cmyk {
        fragments.push(Fragment {
            rect: Rect::default(),
            kind: FragmentKind::PushBoxCmyk {
                background: None,
                borders: charta_css::BorderCmykColors {
                    left: Some(cmyk),
                    ..charta_css::BorderCmykColors::default()
                },
            },
            tag: FragmentTag::None,
        });
    }
    fragments.push(Fragment {
        rect: Rect {
            x: Pt(rule_x),
            y: band_top_y,
            width: Pt(rule_w),
            height: Pt(band_height),
        },
        kind: FragmentKind::Box {
            background: Color::TRANSPARENT,
            background_layers: Vec::new(),
            borders: Borders {
                left: rule,
                ..Borders::default()
            },
            border_radius: CornerRadii::default(),
            box_shadows: Vec::new(),
        },
        tag: FragmentTag::Artifact(ArtifactKind::Layout),
    });
    if rule_cmyk.is_some() {
        fragments.push(Fragment {
            rect: Rect::default(),
            kind: FragmentKind::PopBoxCmyk,
            tag: FragmentTag::None,
        });
    }
}

/// Lays out the children of a CSS multi-column block container into `paginator`.
///
/// # Errors
/// Returns [`LayoutError`] if pagination exceeds the configured page budget.
#[allow(clippy::too_many_lines)]
pub(crate) fn layout_multicol_children(
    paginator: &mut Paginator<'_>,
    children: &[BlockChild],
    style: &ComputedStyle,
    content_x: Pt,
    content_width: Pt,
) -> Result<(), LayoutError> {
    let geom = resolve_column_geometry(style, content_width);
    if geom.count <= 1 || paginator.col_schedule.is_some() {
        // Already inside a virtual-column paginator (or single-column): flow linearly
        // to avoid exponential 13^d balancing recursion on nested multi-column containers.
        return paginator.layout_children_pub(children, content_x, content_width, false);
    }

    let is_rtl = style.direction == Direction::Rtl;
    let segments = partition_segments(children);
    let max_virtual_cols = paginator.max_pages().saturating_mul(geom.count).clamp(
        geom.count,
        paginator.max_pages().saturating_mul(MAX_COLUMN_COUNT),
    );

    for seg in segments {
        match seg {
            MulticolSegment::SpanAll(span_child) => {
                paginator.layout_children_pub(
                    std::slice::from_ref(span_child),
                    content_x,
                    content_width,
                    false,
                )?;
            }
            MulticolSegment::Columns(col_children) => {
                if paginator.page_has_content
                    && paginator.remaining_height() < style.font_size.raw().max(MIN_BAND_HEIGHT)
                {
                    paginator.new_page()?;
                }

                let first_band_h = paginator.remaining_height().max(1.0);
                let rest_band_h = paginator
                    .current_page()
                    .style
                    .content_height()
                    .raw()
                    .max(1.0);
                let base_schedule = ColumnHeightSchedule {
                    cols_per_band: geom.count,
                    first_band_h,
                    rest_band_h,
                    override_from: None,
                };

                let worker_sync = paginator.worker_sync.clone();
                let mut layout_cx = std::mem::take(&mut paginator.layout_cx);
                let style_tree = paginator.style_tree_ref();

                let initial = run_virtual_columns(
                    col_children,
                    geom.column_width,
                    base_schedule,
                    max_virtual_cols,
                    style_tree,
                    paginator.font_cx,
                    &mut layout_cx,
                    worker_sync.clone(),
                );

                let Ok(mut result) = initial else {
                    paginator.layout_cx = layout_cx;
                    return Err(initial.err().unwrap_or(LayoutError::PageBudgetExceeded {
                        limit: paginator.max_pages(),
                    }));
                };

                // Balance columns on the final (or only) band when `column-fill: balance`.
                if style.column_fill == ColumnFill::Balance && !result.pages.is_empty() {
                    let total_cols = result.pages.len();
                    let full_bands = (total_cols - 1) / geom.count;
                    let last_band_start = full_bands * geom.count;
                    let band_limit_h = if full_bands == 0 {
                        first_band_h
                    } else {
                        rest_band_h
                    };
                    let sum_last: f32 = result.col_heights[last_band_start..total_cols]
                        .iter()
                        .copied()
                        .sum();
                    let max_target_cols = (full_bands + 1) * geom.count;

                    let mut lo = (sum_last / geom.count as f32).max(1.0);
                    let mut hi = used_band_height(&result, last_band_start..total_cols)
                        .min(band_limit_h)
                        .max(lo);

                    if hi > lo + 0.5 && sum_last > 0.0 {
                        for _ in 0..BALANCE_MAX_ITERS {
                            if hi - lo < 0.5 {
                                break;
                            }
                            let mid = f32::midpoint(lo, hi);
                            let trial_schedule = ColumnHeightSchedule {
                                cols_per_band: geom.count,
                                first_band_h,
                                rest_band_h,
                                override_from: Some((last_band_start, mid)),
                            };
                            if let Ok(trial) = run_virtual_columns(
                                col_children,
                                geom.column_width,
                                trial_schedule,
                                max_target_cols,
                                style_tree,
                                paginator.font_cx,
                                &mut layout_cx,
                                worker_sync.clone(),
                            ) && trial.pages.len() <= max_target_cols
                            {
                                result = trial;
                                hi = mid;
                            } else {
                                lo = mid;
                            }
                        }
                    }
                }

                paginator.layout_cx = layout_cx;

                // Place virtual columns onto physical pages in bands of `geom.count`.
                let total_cols = result.pages.len();
                let mut band_start = 0_usize;
                while band_start < total_cols {
                    let band_end = (band_start + geom.count).min(total_cols);
                    let band_count = band_end - band_start;
                    let (_, origin_y) = paginator.content_origin();
                    let band_top_y = Pt(origin_y.raw() + paginator.cursor_y.raw());
                    let band_h = used_band_height(&result, band_start..band_end);
                    let target_page_idx = paginator.current_page_idx();

                    for (slot, vp_idx) in (band_start..band_end).enumerate() {
                        let col_x = column_slot_x(content_x, content_width, geom, slot, is_rtl);
                        let dx = col_x.raw();
                        let dy = band_top_y.raw();

                        if let Some(vp) = result.pages.get_mut(vp_idx) {
                            translate_fragments(&mut vp.fragments, dx, dy);
                            paginator
                                .current_page_mut()
                                .fragments
                                .extend(std::mem::take(&mut vp.fragments));
                        }

                        if let Some(layers) = result.page_layers.get_mut(vp_idx) {
                            for mut grp in std::mem::take(layers) {
                                translate_fragments(&mut grp.fragments, dx, dy);
                                paginator.push_layer(target_page_idx, grp);
                            }
                        }

                        for (lp, rect, href, sn) in &result.explicit_links {
                            if *lp == vp_idx {
                                let moved = Rect {
                                    x: Pt(rect.x.raw() + dx),
                                    y: Pt(rect.y.raw() + dy),
                                    width: rect.width,
                                    height: rect.height,
                                };
                                paginator.explicit_links.push((
                                    target_page_idx,
                                    moved,
                                    href.clone(),
                                    *sn,
                                ));
                            }
                        }

                        for anchor in &result.anchors {
                            if anchor.page_index == vp_idx {
                                paginator.record_anchor(
                                    &anchor.name,
                                    Pt(anchor.x.raw() + dx),
                                    Pt(anchor.y.raw() + dy),
                                );
                            }
                        }

                        for bm in &result.bookmarks {
                            if bm.page_index == vp_idx {
                                paginator.bookmarks.push(crate::BookmarkItem {
                                    title: bm.title.clone(),
                                    level: bm.level,
                                    page_index: target_page_idx,
                                    x: Pt(bm.x.raw() + dx),
                                    y: Pt(bm.y.raw() + dy),
                                    open: bm.open,
                                });
                            }
                        }
                    }

                    // Draw vertical `column-rule` centered in each gap between adjacent occupied columns.
                    if band_count >= 2 && style.column_rule.effective_width().raw() > 0.0 {
                        for slot in 0..(band_count - 1) {
                            let col_x = column_slot_x(content_x, content_width, geom, slot, is_rtl);
                            let gap_center_x = if is_rtl {
                                col_x.raw() - geom.column_gap * 0.5
                            } else {
                                col_x.raw() + geom.column_width + geom.column_gap * 0.5
                            };
                            emit_column_rule(
                                &mut paginator.current_page_mut().fragments,
                                style.column_rule,
                                style.cmyk_column_rule_color,
                                gap_center_x,
                                band_top_y,
                                band_h,
                            );
                        }
                    }

                    if band_h > 0.0 {
                        paginator.cursor_y = Pt(paginator.cursor_y.raw() + band_h);
                        paginator.pending_margin_bottom = Pt::ZERO;
                        paginator.page_has_content = true;
                    }

                    band_start = band_end;
                    if band_start < total_cols {
                        paginator.new_page()?;
                    }
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use charta_css::{
        BorderStyle, PageStyle, SizeValue, Stylesheet, parser::parse_stylesheet_into,
        resolve_styles,
    };
    use charta_dom::Document;

    #[test]
    fn resolves_column_geometry_per_w3c_spec() {
        let mut s = ComputedStyle {
            column_count: ColumnCount::Count(3),
            column_gap: SizeValue::Length(Pt(12.0)),
            ..ComputedStyle::default()
        };
        let g = resolve_column_geometry(&s, Pt(324.0));
        assert_eq!(g.count, 3);
        assert!((g.column_width - 100.0).abs() < 1e-3);
        assert!((g.column_gap - 12.0).abs() < 1e-3);

        // `column-width` caps column count when width cannot fit all requested columns.
        s.column_width = ColumnWidth::Length(Pt(160.0));
        let g2 = resolve_column_geometry(&s, Pt(324.0));
        assert_eq!(g2.count, 1);
        assert!((g2.column_width - 324.0).abs() < 1e-3);

        // `column-count: auto` derives count from `column-width`.
        s.column_count = ColumnCount::Auto;
        s.column_width = ColumnWidth::Length(Pt(100.0));
        let g3 = resolve_column_geometry(&s, Pt(324.0));
        assert_eq!(g3.count, 3);
        assert!((g3.column_width - 100.0).abs() < 1e-3);

        // RTL reverses column slot x ordering.
        let ltr0 = column_slot_x(Pt(10.0), Pt(324.0), g, 0, false);
        let ltr2 = column_slot_x(Pt(10.0), Pt(324.0), g, 2, false);
        let rtl0 = column_slot_x(Pt(10.0), Pt(324.0), g, 0, true);
        let rtl2 = column_slot_x(Pt(10.0), Pt(324.0), g, 2, true);
        assert!((ltr0.raw() - 10.0).abs() < 1e-3);
        assert!((ltr2.raw() - 234.0).abs() < 1e-3);
        assert!((rtl0.raw() - 234.0).abs() < 1e-3);
        assert!((rtl2.raw() - 10.0).abs() < 1e-3);
    }

    #[test]
    fn lays_out_balanced_multicol_with_rule_span_all_and_page_breaks() {
        let html = r#"
            <style>
              @page { size: 400pt 220pt; margin: 20pt; }
              .cols {
                column-count: 2;
                column-gap: 16pt;
                column-rule: 1pt solid #334155;
                column-fill: balance;
              }
              .span { column-span: all; margin: 6pt 0; font-weight: 700; }
              p { margin: 0 0 6pt 0; font-size: 10pt; line-height: 1.2; }
            </style>
            <div class="cols">
              <p>Alpha one two three four five six</p>
              <p>Beta one two three four five six</p>
              <p>Gamma one two three four five six</p>
              <p>Delta one two three four five six</p>
              <div class="span">Full Width Interlude</div>
              <p>Epsilon one two three four five six</p>
              <p>Zeta one two three four five six</p>
            </div>
        "#;
        let doc = Document::parse_html(html).unwrap();
        let mut sheet = Stylesheet::default();
        for css in doc.style_sheets() {
            parse_stylesheet_into(&css, &mut sheet);
        }
        let style_tree = resolve_styles(&doc, &sheet, PageStyle::default());
        let mut font_cx = crate::FontContext::new();
        let layout = crate::layout_document(&doc, &style_tree, &mut font_cx, 10).unwrap();

        let p0 = &layout.pages[0];
        let rules: Vec<&Fragment> = p0
            .fragments
            .iter()
            .filter(|f| {
                matches!(
                    f.kind,
                    FragmentKind::Box { borders, .. }
                        if borders.left.style == BorderStyle::Solid
                            && (borders.left.width.raw() - 1.0).abs() < 0.05
                            && f.rect.height.raw() > 0.0
                )
            })
            .collect();
        assert!(
            !rules.is_empty(),
            "expected at least one column-rule box fragment"
        );
        // Rule centered in 16pt gap of 360pt content box starting at x=20pt -> center at 200pt.
        assert!((rules[0].rect.x.raw() + 0.5 - 200.0).abs() < 0.5);

        // Text should be placed across both left (< 200pt) and right (> 200pt) columns.
        let text_xs: Vec<f32> = p0
            .fragments
            .iter()
            .filter(|f| matches!(f.kind, FragmentKind::TextLine { .. }))
            .map(|f| f.rect.x.raw())
            .collect();
        assert!(text_xs.iter().any(|&x| x < 100.0));
        assert!(text_xs.iter().any(|&x| x > 200.0));
    }

    #[test]
    fn fragments_multicol_auto_across_multiple_pages_and_rtl() {
        use std::fmt::Write;
        let mut body = String::new();
        for i in 0..24 {
            let _ = write!(
                body,
                "<p>Line item {i} filler text to overflow columns cleanly.</p>"
            );
        }
        let html = format!(
            r#"
            <style>
              @page {{ size: 360pt 140pt; margin: 16pt; }}
              .mc {{ column-count: 2; column-gap: 12pt; column-fill: auto; direction: rtl; }}
              p {{ margin: 0 0 8pt 0; font-size: 10pt; }}
            </style>
            <div class="mc">{body}</div>
            "#
        );
        let doc = Document::parse_html(&html).unwrap();
        let mut sheet = Stylesheet::default();
        for css in doc.style_sheets() {
            parse_stylesheet_into(&css, &mut sheet);
        }
        let style_tree = resolve_styles(&doc, &sheet, PageStyle::default());
        let mut font_cx = crate::FontContext::new();
        let layout = crate::layout_document(&doc, &style_tree, &mut font_cx, 20).unwrap();
        assert!(
            layout.pages.len() >= 2,
            "expected multi-page column overflow, got {} page(s)",
            layout.pages.len()
        );
    }

    #[test]
    fn caps_extreme_column_count_and_tiny_column_width() {
        let s1 = ComputedStyle {
            column_count: ColumnCount::Count(u16::MAX),
            ..ComputedStyle::default()
        };
        assert_eq!(
            resolve_column_geometry(&s1, Pt(500.0)).count,
            MAX_COLUMN_COUNT
        );

        let s2 = ComputedStyle {
            column_width: ColumnWidth::Length(Pt(0.01)),
            ..ComputedStyle::default()
        };
        assert_eq!(
            resolve_column_geometry(&s2, Pt(500.0)).count,
            MAX_COLUMN_COUNT
        );
    }

    #[test]
    fn nested_multicol_does_not_blow_up() {
        let mut open = String::new();
        let mut close = String::new();
        for _ in 0..10 {
            open.push_str("<div class=\"mc\">");
            close.push_str("</div>");
        }
        let html = format!(
            r"
            <style>
              @page {{ size: 400pt 300pt; margin: 20pt; }}
              .mc {{ column-count: 2; column-gap: 8pt; column-fill: balance; }}
              p {{ margin: 0 0 4pt 0; font-size: 9pt; }}
            </style>
            {open}<p>Deeply nested balanced multicol content.</p><p>Second paragraph.</p>{close}
            "
        );
        let doc = Document::parse_html(&html).unwrap();
        let mut sheet = Stylesheet::default();
        for css in doc.style_sheets() {
            parse_stylesheet_into(&css, &mut sheet);
        }
        let style_tree = resolve_styles(&doc, &sheet, PageStyle::default());
        let mut font_cx = crate::FontContext::new();
        let layout = crate::layout_document(&doc, &style_tree, &mut font_cx, 10).unwrap();
        assert_ne!(layout.pages.len(), 0);
    }
}
