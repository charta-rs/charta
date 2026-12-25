//! Book Paged Media features:
//! - CSS GCPM `target-counter(attr(href), page [, <style>])` and `leader(<pattern>)`
//!   for generated Tables of Contents with vertically aligned leader glyphs and clickable links
//! - CSS GCPM Footnotes (`@page { @footnote { ... } }`, `float: footnote`,
//!   `::footnote-call`, `::footnote-marker`, and `counter(footnote)`).

use std::collections::HashMap;

use charta_css::{
    ComputedStyle, ContentItem, ContentValue, Display, LeaderPattern, Pt, StyleTree, VerticalAlign,
    Visibility,
};
use parley::{FontContext as ParleyFontContext, LayoutContext};

use crate::block::{BlockChild, BlockNode, has_visible_box};
use crate::inline::{ActiveDecorations, InlineItem, TextBrush, shape_inline_items_with_indent};
use crate::media::resolve_background_layers;
use crate::paged::PageTrackingState;
use crate::table::{layout_unpaginated_children, translate_fragments};
use crate::{
    ArtifactKind, Fragment, FragmentKind, FragmentTag, PageFragment, Rect, ShapedGlyphRun,
    StructNodeId,
};

// ============================================================================
// Part 1: `target-counter()` & `leader()` (Tables of Contents)
// ============================================================================

/// An inline block containing `target-counter()` or `leader()` whose final text runs
/// are resolved in Phase 2 once all target page numbers are known.
#[derive(Debug, Clone)]
pub(crate) struct DeferredInlineBlock {
    pub items: Vec<InlineItem>,
    pub block_style: ComputedStyle,
    pub apply_text_indent: bool,
    /// `(page_idx, fragment_idx, line_x, line_width)` for each emitted line of this inline block.
    pub placements: Vec<(usize, usize, Pt, Pt)>,
}

/// Returns `true` if `items` contains any `target-counter()` or `leader()` items requiring
/// Phase 2 resolution.
#[must_use]
pub(crate) fn has_deferred_toc_items(items: &[InlineItem]) -> bool {
    items.iter().any(|it| {
        matches!(
            it,
            InlineItem::TargetCounter { .. } | InlineItem::Leader { .. }
        )
    })
}

/// Computes the 1-based display page number (`counter(page)`) for every physical page,
/// honoring `@page { counter-reset: page ... }` and element `counter-reset: page`.
#[must_use]
pub(crate) fn compute_display_page_numbers(
    pages: &[PageFragment],
    style_tree: &StyleTree,
    tracking: &PageTrackingState,
) -> Vec<i32> {
    let mut numbers = Vec::with_capacity(pages.len());
    let mut current: i32 = 0;
    for (page_idx, page) in pages.iter().enumerate() {
        let resolved =
            style_tree.resolve_page(page.page_number, page.page_name.as_deref(), page.is_blank);
        let elem_reset = tracking
            .page_counter_resets
            .get(page_idx)
            .copied()
            .flatten();
        if let Some(reset_val) = elem_reset.or(resolved.page_counter_reset) {
            current = reset_val;
        } else {
            current = current.saturating_add(1);
        }
        numbers.push(current);
    }
    numbers
}

/// Phase 2 pass: resolves all `target-counter()` page numbers and expands `leader()`
/// glyphs across remaining line width so trailing page numbers align flush-right and
/// leader dots align vertically across rows.
#[allow(clippy::too_many_lines)]
pub(crate) fn resolve_deferred_toc_lines(
    pages: &mut [PageFragment],
    deferred: &[DeferredInlineBlock],
    anchor_map: &HashMap<String, (usize, Pt, Pt)>,
    display_page_numbers: &[i32],
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
) {
    if deferred.is_empty() {
        return;
    }

    let total_pages = i32::try_from(pages.len()).unwrap_or(i32::MAX);

    for entry in deferred {
        if entry.placements.is_empty() {
            continue;
        }

        // 1. Substitute every `TargetCounter` with its resolved formatted counter text.
        let mut resolved_items: Vec<InlineItem> = Vec::with_capacity(entry.items.len());
        let mut leader_pos: Option<usize> = None;

        for item in &entry.items {
            match item {
                InlineItem::TargetCounter {
                    target_anchor,
                    counter,
                    counter_style,
                    style,
                    decorations,
                    inline_opacity,
                    link_href,
                    struct_node,
                    link_struct_node,
                } => {
                    let val = if counter.eq_ignore_ascii_case("pages") {
                        total_pages
                    } else if let Some(&(target_page_idx, _, _)) = anchor_map.get(target_anchor) {
                        display_page_numbers
                            .get(target_page_idx)
                            .copied()
                            .unwrap_or_else(|| i32::try_from(target_page_idx + 1).unwrap_or(1))
                    } else {
                        0
                    };
                    let formatted = counter_style.format(val);
                    resolved_items.push(InlineItem::Text {
                        text: formatted,
                        style: style.clone(),
                        preserve_whitespace: true,
                        decorations: *decorations,
                        inline_opacity: *inline_opacity,
                        link_href: link_href.clone(),
                        struct_node: *struct_node,
                        link_struct_node: *link_struct_node,
                    });
                }
                InlineItem::Leader { .. } => {
                    if leader_pos.is_none() {
                        leader_pos = Some(resolved_items.len());
                    }
                    resolved_items.push(item.clone());
                }
                other => resolved_items.push(other.clone()),
            }
        }

        let Some(l_idx) = leader_pos else {
            // No `leader()`: re-shape normally with resolved `target-counter()` values.
            let line_w = entry.placements[0].3;
            let shaped = shape_inline_items_with_indent(
                &resolved_items,
                &entry.block_style,
                entry.apply_text_indent,
                line_w,
                font_cx,
                layout_cx,
            );
            for (i, &(page_idx, frag_idx, _, _)) in entry.placements.iter().enumerate() {
                if let Some(line) = shaped.get(i)
                    && let Some(page) = pages.get_mut(page_idx)
                    && let Some(frag) = page.fragments.get_mut(frag_idx)
                {
                    frag.kind = FragmentKind::TextLine {
                        runs: line.runs.clone(),
                        baseline: line.baseline,
                    };
                }
            }
            continue;
        };

        // 2. Has a `leader()`: split into left items, leader spec, and right items.
        let left_items = &resolved_items[..l_idx];
        let leader_item = &resolved_items[l_idx];
        let right_items = &resolved_items[l_idx + 1..];

        let InlineItem::Leader {
            pattern,
            style: leader_style,
            decorations: leader_dec,
            inline_opacity: leader_opacity,
            link_href: leader_href,
            struct_node: leader_sn,
            link_struct_node: leader_link_sn,
        } = leader_item
        else {
            continue;
        };

        // Shape the right-hand part unwrapped so we know its exact advance.
        let mut right_block_style = entry.block_style.clone();
        right_block_style.text_align = charta_css::TextAlign::Left;
        right_block_style.text_indent = charta_css::TextIndent::default();
        let right_lines = shape_inline_items_with_indent(
            right_items,
            &right_block_style,
            false,
            Pt(10_000.0),
            font_cx,
            layout_cx,
        );
        let (right_runs, right_w) = if let Some(rl) = right_lines.into_iter().next() {
            let adv = rl
                .runs
                .iter()
                .map(|r| r.x_offset.raw() + r.advance.raw())
                .fold(0.0_f32, f32::max);
            (rl.runs, adv)
        } else {
            (Vec::new(), 0.0)
        };

        // Shape the left-hand part within the target line width.
        let (_, _, _, last_line_w) = *entry.placements.last().unwrap();
        let mut left_block_style = entry.block_style.clone();
        left_block_style.text_align = charta_css::TextAlign::Left;
        let left_lines = shape_inline_items_with_indent(
            left_items,
            &left_block_style,
            entry.apply_text_indent,
            last_line_w,
            font_cx,
            layout_cx,
        );

        // Update any preceding wrapped lines of the left title (if multi-line).
        let placement_count = entry.placements.len();
        let last_placement = entry.placements[placement_count - 1];
        if placement_count > 1 {
            for (i, &(page_idx, frag_idx, _, _)) in
                entry.placements[..placement_count - 1].iter().enumerate()
            {
                if let Some(line) = left_lines.get(i)
                    && let Some(page) = pages.get_mut(page_idx)
                    && let Some(frag) = page.fragments.get_mut(frag_idx)
                {
                    frag.kind = FragmentKind::TextLine {
                        runs: line.runs.clone(),
                        baseline: line.baseline,
                    };
                }
            }
        }

        // Compose the final line: [left_last_runs] + [aligned leader runs] + [flush-right runs].
        let (page_idx, frag_idx, _, line_w) = last_placement;
        let Some(page) = pages.get_mut(page_idx) else {
            continue;
        };
        let Some(frag) = page.fragments.get_mut(frag_idx) else {
            continue;
        };
        let orig_baseline = match &frag.kind {
            FragmentKind::TextLine { baseline, .. } => *baseline,
            _ => Pt(entry.block_style.font_size.raw()),
        };

        let mut final_runs: Vec<ShapedGlyphRun> = Vec::new();
        let mut line_baseline = orig_baseline;
        let left_end_x = if let Some(last_left) = left_lines.last() {
            line_baseline = last_left.baseline;
            let end = last_left
                .runs
                .iter()
                .map(|r| r.x_offset.raw() + r.advance.raw())
                .fold(0.0_f32, f32::max);
            final_runs.extend(last_left.runs.clone());
            end
        } else {
            0.0
        };

        let right_x = (line_w.raw() - right_w).max(left_end_x + 2.0);
        let pad = (leader_style.font_size.raw() * 0.25).max(2.0);
        let gap_start = left_end_x + pad;
        let gap_end = right_x - pad;

        if gap_end > gap_start && !matches!(pattern, LeaderPattern::Space) {
            let unit_str: &str = match pattern {
                LeaderPattern::Dotted => ". ",
                LeaderPattern::Solid => "_",
                LeaderPattern::Space => " ",
                LeaderPattern::String(s) => {
                    if s.is_empty() {
                        " "
                    } else {
                        s.as_str()
                    }
                }
            };
            let leader_runs = build_aligned_leader_runs(
                unit_str,
                gap_start,
                gap_end,
                line_baseline,
                leader_style,
                *leader_dec,
                *leader_opacity,
                leader_href.clone(),
                *leader_sn,
                *leader_link_sn,
                font_cx,
                layout_cx,
            );
            final_runs.extend(leader_runs);
        }

        for mut run in right_runs {
            run.x_offset = Pt(run.x_offset.raw() + right_x);
            run.baseline_offset = line_baseline;
            final_runs.push(run);
        }

        frag.kind = FragmentKind::TextLine {
            runs: final_runs,
            baseline: line_baseline,
        };
    }
}

#[allow(clippy::too_many_arguments)]
fn build_aligned_leader_runs(
    unit: &str,
    gap_start: f32,
    gap_end: f32,
    line_baseline: Pt,
    style: &ComputedStyle,
    decorations: ActiveDecorations,
    inline_opacity: f32,
    link_href: Option<String>,
    struct_node: Option<StructNodeId>,
    link_struct_node: Option<StructNodeId>,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
) -> Vec<ShapedGlyphRun> {
    let mut leader_style = style.clone();
    leader_style.text_align = charta_css::TextAlign::Left;
    leader_style.text_indent = charta_css::TextIndent::default();
    leader_style.white_space = charta_css::WhiteSpace::Pre;

    let probe_item = InlineItem::Text {
        text: unit.to_owned(),
        style: leader_style.clone(),
        preserve_whitespace: true,
        decorations,
        inline_opacity,
        link_href: link_href.clone(),
        struct_node,
        link_struct_node,
    };
    let probe_lines = shape_inline_items_with_indent(
        &[probe_item],
        &leader_style,
        false,
        Pt(10_000.0),
        font_cx,
        layout_cx,
    );
    let unit_w = probe_lines
        .first()
        .map_or(0.0, |l| l.runs.iter().map(|r| r.advance.raw()).sum::<f32>());
    if unit_w <= 0.1 {
        return Vec::new();
    }

    // Snap start X to a multiple of `unit_w` so leader columns align vertically across rows.
    let snapped_start = (gap_start / unit_w).ceil() * unit_w;
    if snapped_start >= gap_end {
        return Vec::new();
    }
    let count = ((gap_end - snapped_start) / unit_w).floor() as usize;
    if count == 0 {
        return Vec::new();
    }
    // Cap repetitions defensively against zero-width / microscopic font attacks.
    let count = count.min(2_000);
    let repeated = unit.repeat(count);
    let full_item = InlineItem::Text {
        text: repeated,
        style: leader_style.clone(),
        preserve_whitespace: true,
        decorations,
        inline_opacity,
        link_href,
        struct_node,
        link_struct_node,
    };
    let lines = shape_inline_items_with_indent(
        &[full_item],
        &leader_style,
        false,
        Pt(10_000.0),
        font_cx,
        layout_cx,
    );
    let Some(first_line) = lines.into_iter().next() else {
        return Vec::new();
    };
    first_line
        .runs
        .into_iter()
        .map(|mut run| {
            run.x_offset = Pt(run.x_offset.raw() + snapped_start);
            run.baseline_offset = line_baseline;
            run
        })
        .collect()
}

// ============================================================================
// Part 2: CSS Footnotes (`@footnote` / `float: footnote`)
// ============================================================================

/// A `float: footnote` element attached inline at its call site.
#[derive(Debug, Clone)]
pub(crate) struct FootnoteItem {
    /// Default document-wide 1-based ordinal (overridden if `@page { counter-reset: footnote }` is set).
    pub ordinal: i32,
    pub call_style: ComputedStyle,
    pub marker_style: ComputedStyle,
    pub body: BlockNode,
    pub struct_node: Option<StructNodeId>,
}

/// A laid-out footnote committed to the bottom `@footnote` area of the current page.
#[derive(Debug, Clone)]
pub(crate) struct CommittedFootnote {
    pub height: f32,
    pub fragments: Vec<Fragment>,
}

/// Default `::footnote-call` style when no UA/author rule matched.
#[must_use]
pub(crate) fn default_footnote_call_style(parent: &ComputedStyle) -> ComputedStyle {
    let mut st = parent.clone();
    st.display = Display::Inline;
    st.font_size = Pt((parent.font_size.raw() * 0.75).max(6.0));
    st.vertical_align = VerticalAlign::Super;
    st.content = ContentValue::Items(vec![ContentItem::Counter {
        name: String::from("footnote"),
        style: charta_css::CounterStyle::Decimal,
    }]);
    st
}

/// Default `::footnote-marker` style when no UA/author rule matched.
#[must_use]
pub(crate) fn default_footnote_marker_style(fn_style: &ComputedStyle) -> ComputedStyle {
    let mut st = fn_style.clone();
    st.display = Display::Inline;
    st.content = ContentValue::Items(vec![
        ContentItem::Counter {
            name: String::from("footnote"),
            style: charta_css::CounterStyle::Decimal,
        },
        ContentItem::Literal(String::from(". ")),
    ]);
    st
}

/// Evaluates `::footnote-call` or `::footnote-marker` `ContentValue` using the active `footnote` counter.
#[must_use]
pub(crate) fn eval_footnote_pseudo_text(content: &ContentValue, ordinal: i32) -> String {
    match content {
        ContentValue::None => String::new(),
        ContentValue::Normal => ordinal.to_string(),
        ContentValue::Items(items) => {
            let mut out = String::new();
            for item in items {
                match item {
                    ContentItem::Literal(s) => out.push_str(s),
                    ContentItem::Counter { name, style }
                        if name.eq_ignore_ascii_case("footnote") =>
                    {
                        out.push_str(&style.format(ordinal));
                    }
                    ContentItem::Counter { style, .. } => {
                        out.push_str(&style.format(ordinal));
                    }
                    _ => {}
                }
            }
            out
        }
    }
}

/// Lays out a single footnote body with its `::footnote-marker` prepended into the footnote area's
/// inner content width, returning `(total_height, fragments)` relative to `(0, 0)`.
pub(crate) fn layout_footnote_entry(
    item: &FootnoteItem,
    effective_ordinal: i32,
    area_style: &ComputedStyle,
    inner_width: Pt,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
) -> CommittedFootnote {
    let mut body = item.body.clone();
    // Footnotes inherit `@footnote` font-size if the author didn't explicitly style a different size.
    if (body.style.font_size.raw() - 12.0).abs() < 0.01 && area_style.font_size.raw() < 11.9 {
        apply_default_footnote_font_size(&mut body, area_style.font_size);
    }

    let marker_text = eval_footnote_pseudo_text(&item.marker_style.content, effective_ordinal);
    if !marker_text.is_empty() {
        let mut marker_style = item.marker_style.clone();
        if (marker_style.font_size.raw() - 12.0).abs() < 0.01 && area_style.font_size.raw() < 11.9 {
            marker_style.font_size = area_style.font_size;
        }
        let marker_inline = InlineItem::Text {
            text: marker_text,
            style: marker_style.clone(),
            preserve_whitespace: true,
            decorations: ActiveDecorations::default().merge_with(
                marker_style.text_decoration,
                marker_style.color,
                1.0,
            ),
            inline_opacity: 1.0,
            link_href: None,
            struct_node: item.struct_node,
            link_struct_node: None,
        };
        prepend_marker_to_block(&mut body, marker_inline);
    }

    let (h, frags) = layout_unpaginated_children(
        &[BlockChild::Block(body)],
        Pt::ZERO,
        inner_width,
        font_cx,
        layout_cx,
    );
    CommittedFootnote {
        height: h.max(0.0),
        fragments: frags,
    }
}

fn apply_default_footnote_font_size(block: &mut BlockNode, target_size: Pt) {
    block.style.font_size = target_size;
    for child in &mut block.children {
        match child {
            BlockChild::Inline { items, style, .. } => {
                style.font_size = target_size;
                for it in items {
                    if let InlineItem::Text { style: s, .. } = it {
                        s.font_size = target_size;
                    }
                }
            }
            BlockChild::Block(b) => apply_default_footnote_font_size(b, target_size),
            _ => {}
        }
    }
}

fn prepend_marker_to_block(block: &mut BlockNode, marker: InlineItem) {
    if let Some(first) = block.children.first_mut() {
        match first {
            BlockChild::Inline { items, .. } => {
                items.insert(0, marker);
                return;
            }
            BlockChild::Block(inner) => {
                prepend_marker_to_block(inner, marker);
                return;
            }
            _ => {}
        }
    }
    let st = block.style.clone();
    let tag = block.tag;
    block.children.insert(
        0,
        BlockChild::Inline {
            items: vec![marker],
            style: st,
            tag,
            anchors: Vec::new(),
            string_sets: Vec::new(),
        },
    );
}

/// Computes the vertical chrome (`margin + border + padding`) of the `@footnote` area itself.
#[must_use]
pub(crate) fn footnote_area_chrome_height(area_style: &ComputedStyle) -> f32 {
    let bw = area_style.borders.widths();
    area_style.margin.vertical().raw() + bw.vertical().raw() + area_style.padding.vertical().raw()
}

/// Emits the bottom-anchored `@footnote` area container box and all committed footnotes
/// onto `page`.
pub(crate) fn emit_footnote_area(
    page: &mut PageFragment,
    area_style: &ComputedStyle,
    footnotes: Vec<CommittedFootnote>,
    reserved_height: f32,
) {
    if footnotes.is_empty() {
        return;
    }

    let bw = area_style.borders.widths();
    let content_x = page.style.margin.left.raw();
    let content_w = page.style.content_width().raw();
    let page_content_bottom = page.style.margin.top.raw() + page.style.content_height().raw();

    let border_box_x = content_x + area_style.margin.left.raw();
    let border_box_w = (content_w - area_style.margin.horizontal().raw()).max(1.0);
    let border_box_h = (reserved_height - area_style.margin.vertical().raw()).max(0.0);
    let border_box_y = (page_content_bottom - reserved_height + area_style.margin.top.raw())
        .max(page.style.margin.top.raw());

    let bg_layers =
        resolve_background_layers(area_style, crate::resources::AssetContext::default());
    if area_style.visibility == Visibility::Visible && has_visible_box(area_style, &bg_layers) {
        page.fragments.push(Fragment {
            rect: Rect {
                x: Pt(border_box_x),
                y: Pt(border_box_y),
                width: Pt(border_box_w),
                height: Pt(border_box_h),
            },
            kind: FragmentKind::Box {
                background: area_style.background_color,
                background_layers: bg_layers,
                borders: area_style.borders,
                border_radius: area_style.border_radius,
                box_shadows: area_style.box_shadows.clone(),
            },
            tag: FragmentTag::Artifact(ArtifactKind::Layout),
        });
    }

    let inner_x = border_box_x + bw.left.raw() + area_style.padding.left.raw();
    let mut cursor_y = border_box_y + bw.top.raw() + area_style.padding.top.raw();

    for mut fn_entry in footnotes {
        translate_fragments(&mut fn_entry.fragments, inner_x, cursor_y);
        page.fragments.extend(fn_entry.fragments);
        cursor_y += fn_entry.height;
    }
}
