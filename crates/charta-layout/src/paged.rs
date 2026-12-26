//! CSS Paged Media Level 3 & GCPM layout engine:
//! - All 16 `@page` margin boxes with W3C §5.2 variable dimension sizing
//! - `counter(page)` / `counter(pages)` with `counter-reset: page` and counter styles
//! - `string-set` + `string(name, first | start | last | first-except)`
//! - `position: running(name)` + `element(name, first | start | last | first-except)`
//! - Clickable link extraction & internal `#id` anchor destination resolution.

use std::collections::HashMap;

use charta_css::{
    BoxSizing, ContentItem, ContentValue, MarginBoxKind, MarginBoxStyle, PageStyle, Pt,
    StringPolicy, StyleTree, VerticalAlign,
};
use charta_dom::{Document, NodeId};
use parley::{FontContext as ParleyFontContext, LayoutContext};
#[cfg(feature = "parallel")]
use rayon::prelude::*;

use crate::accessibility::mark_fragments_as_artifact;
use crate::block::{BlockChild, BlockNode, has_visible_box};
use crate::inline::{ActiveDecorations, InlineItem, PreparedInline, TextBrush, shape_inline_items};
use crate::media::resolve_background_layers;
use crate::table::{
    layout_unpaginated_children, measure_block_intrinsic_widths, translate_fragments,
};
use crate::{
    ArtifactKind, Fragment, FragmentKind, FragmentTag, LinkAnnotation, LinkTarget, PageFragment,
    Rect, StructNodeId, StructRole, StructTree, WorkerFontSync,
};

/// One `string-set` assignment recorded on a specific physical page.
#[derive(Debug, Clone)]
pub(crate) struct StringEvent {
    pub name: String,
    pub value: String,
    pub at_page_start: bool,
}

/// One `position: running(name)` element captured on a specific physical page.
#[derive(Debug, Clone)]
pub(crate) struct RunningEvent {
    pub name: String,
    pub block: BlockNode,
    pub at_page_start: bool,
}

/// Per-page GCPM events collected during Phase 1 pagination.
#[derive(Debug, Default)]
pub(crate) struct PageTrackingState {
    pub string_events: Vec<Vec<StringEvent>>,
    pub running_events: Vec<Vec<RunningEvent>>,
    pub page_counter_resets: Vec<Option<i32>>,
}

impl PageTrackingState {
    fn ensure_page(&mut self, page_idx: usize) {
        if self.string_events.len() <= page_idx {
            self.string_events.resize_with(page_idx + 1, Vec::new);
            self.running_events.resize_with(page_idx + 1, Vec::new);
            self.page_counter_resets.resize(page_idx + 1, None);
        }
    }

    pub(crate) fn record_string_set(
        &mut self,
        page_idx: usize,
        name: String,
        value: String,
        at_page_start: bool,
    ) {
        self.ensure_page(page_idx);
        self.string_events[page_idx].push(StringEvent {
            name,
            value,
            at_page_start,
        });
    }

    pub(crate) fn record_running(
        &mut self,
        page_idx: usize,
        name: String,
        block: BlockNode,
        at_page_start: bool,
    ) {
        self.ensure_page(page_idx);
        self.running_events[page_idx].push(RunningEvent {
            name,
            block,
            at_page_start,
        });
    }

    pub(crate) fn record_page_counter_reset(&mut self, page_idx: usize, value: i32) {
        self.ensure_page(page_idx);
        self.page_counter_resets[page_idx] = Some(value);
    }
}

/// Evaluates a `string-set` or `bookmark-label` content-item list against a DOM element.
#[must_use]
pub(crate) fn evaluate_node_content_items(
    doc: &Document,
    node_id: NodeId,
    items: &[ContentItem],
) -> String {
    let mut out = String::new();
    for item in items {
        match item {
            ContentItem::Literal(s) => out.push_str(s),
            ContentItem::Attr(attr_name) => {
                if let Some(el) = doc.element(node_id)
                    && let Some(val) = el.attr(attr_name)
                {
                    out.push_str(val);
                }
            }
            ContentItem::ContentText => {
                let raw = doc.text_content(node_id);
                out.push_str(&collapse_ws(&raw));
            }
            ContentItem::ContentFirstLetter => {
                let raw = doc.text_content(node_id);
                let trimmed = raw.trim();
                if let Some(ch) = trimmed.chars().next() {
                    out.push(ch);
                }
            }
            ContentItem::Counter { .. }
            | ContentItem::StringRef { .. }
            | ContentItem::ElementRef { .. }
            | ContentItem::TargetCounter { .. }
            | ContentItem::TargetText { .. }
            | ContentItem::Leader(_) => {}
        }
    }
    out
}

/// Collapses runs of ASCII whitespace into single spaces and trims ends.
#[must_use]
pub(crate) fn collapse_ws(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_ws = false;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !prev_ws && !out.is_empty() {
                out.push(' ');
            }
            prev_ws = true;
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

struct PageEvalContext<'a> {
    display_page: i32,
    total_pages: i32,
    entry_strings: &'a HashMap<String, String>,
    page_strings: &'a [StringEvent],
    entry_running: &'a HashMap<String, BlockNode>,
    page_running: &'a [RunningEvent],
}

impl PageEvalContext<'_> {
    fn resolve_string(&self, name: &str, policy: StringPolicy) -> String {
        let mut page_matches = self.page_strings.iter().filter(|e| e.name == name);
        match policy {
            StringPolicy::First => {
                if let Some(first) = page_matches.next() {
                    first.value.clone()
                } else {
                    self.entry_strings.get(name).cloned().unwrap_or_default()
                }
            }
            StringPolicy::Start => {
                if let Some(first) = page_matches.next()
                    && first.at_page_start
                {
                    return first.value.clone();
                }
                self.entry_strings.get(name).cloned().unwrap_or_default()
            }
            StringPolicy::Last => {
                if let Some(last) = page_matches.next_back() {
                    last.value.clone()
                } else {
                    self.entry_strings.get(name).cloned().unwrap_or_default()
                }
            }
            StringPolicy::FirstExcept => {
                if page_matches.next().is_some() {
                    String::new()
                } else {
                    self.entry_strings.get(name).cloned().unwrap_or_default()
                }
            }
        }
    }

    fn resolve_running(&self, name: &str, policy: StringPolicy) -> Option<&BlockNode> {
        let mut page_matches = self.page_running.iter().filter(|e| e.name == name);
        match policy {
            StringPolicy::First => {
                if let Some(first) = page_matches.next() {
                    Some(&first.block)
                } else {
                    self.entry_running.get(name)
                }
            }
            StringPolicy::Start => {
                if let Some(first) = page_matches.next()
                    && first.at_page_start
                {
                    return Some(&first.block);
                }
                self.entry_running.get(name)
            }
            StringPolicy::Last => {
                if let Some(last) = page_matches.next_back() {
                    Some(&last.block)
                } else {
                    self.entry_running.get(name)
                }
            }
            StringPolicy::FirstExcept => {
                if page_matches.next().is_some() {
                    None
                } else {
                    self.entry_running.get(name)
                }
            }
        }
    }

    fn eval_text_items(&self, items: &[ContentItem]) -> String {
        let mut out = String::new();
        for item in items {
            match item {
                ContentItem::Literal(s) => out.push_str(s),
                ContentItem::Counter { name, style } => {
                    if name.eq_ignore_ascii_case("page") {
                        out.push_str(&style.format(self.display_page));
                    } else if name.eq_ignore_ascii_case("pages") {
                        out.push_str(&style.format(self.total_pages));
                    }
                }
                ContentItem::StringRef { name, policy } => {
                    out.push_str(&self.resolve_string(name, *policy));
                }
                ContentItem::ElementRef { .. }
                | ContentItem::Attr(_)
                | ContentItem::ContentText
                | ContentItem::ContentFirstLetter
                | ContentItem::TargetCounter { .. }
                | ContentItem::TargetText { .. }
                | ContentItem::Leader(_) => {}
            }
        }
        out
    }

    fn find_running_element(&self, items: &[ContentItem]) -> Option<&BlockNode> {
        for item in items {
            if let ContentItem::ElementRef { name, policy } = item {
                return self.resolve_running(name, *policy);
            }
        }
        None
    }
}

/// Minimum physical page count before Phase 2 margin box layout fans out across Rayon threads.
#[cfg(feature = "parallel")]
const PARALLEL_MARGIN_PAGES_THRESHOLD: usize = 16;

/// Precomputed per-page state used when laying out margin boxes concurrently with Rayon.
#[cfg(feature = "parallel")]
struct PageMarginJob {
    page_idx: usize,
    page_style: PageStyle,
    background_color: charta_css::Color,
    prepress: crate::PrepressSettings,
    margin_boxes: Vec<MarginBoxStyle>,
    display_page: i32,
    entry_strings: HashMap<String, String>,
    entry_running: HashMap<String, BlockNode>,
}

fn push_page_background(
    page: &mut PageFragment,
    background: charta_css::Color,
    prepress: crate::PrepressSettings,
) {
    if background.a == 0 {
        return;
    }
    let bleed = prepress.bleed.raw().max(0.0);
    let bg_frag = Fragment {
        rect: Rect {
            x: Pt(-bleed),
            y: Pt(-bleed),
            width: Pt(page.style.size.width.raw() + 2.0 * bleed),
            height: Pt(page.style.size.height.raw() + 2.0 * bleed),
        },
        kind: FragmentKind::Box {
            background,
            background_layers: Vec::new(),
            borders: charta_css::Borders::default(),
            border_radius: charta_css::CornerRadii::default(),
            box_shadows: Vec::new(),
        },
        tag: FragmentTag::Artifact(ArtifactKind::Background),
    };
    if let Some(cmyk) = prepress.background_cmyk {
        page.fragments.insert(
            0,
            Fragment {
                rect: Rect::default(),
                kind: FragmentKind::PopBoxCmyk,
                tag: FragmentTag::None,
            },
        );
        page.fragments.insert(0, bg_frag);
        page.fragments.insert(
            0,
            Fragment {
                rect: Rect::default(),
                kind: FragmentKind::PushBoxCmyk {
                    background: Some(cmyk),
                    borders: charta_css::BorderCmykColors::default(),
                },
                tag: FragmentTag::None,
            },
        );
    } else {
        page.fragments.insert(0, bg_frag);
    }
}

/// Phase 2 pagination pass: resolves per-page counters, running strings/elements, `@page`
/// backgrounds, pre-press settings, and lays out all active `@page` margin boxes (up to 16 per page).
#[allow(clippy::too_many_lines)]
pub(crate) fn render_all_page_margin_boxes(
    pages: &mut [PageFragment],
    style_tree: &StyleTree,
    tracking: &PageTrackingState,
    font_cx: &mut ParleyFontContext,
    worker_sync: &WorkerFontSync,
    layout_cx: &mut LayoutContext<TextBrush>,
) {
    let total_pages = i32::try_from(pages.len()).unwrap_or(i32::MAX);
    #[cfg(not(feature = "parallel"))]
    let _ = worker_sync;

    #[cfg(feature = "parallel")]
    let run_sequential = pages.len() < PARALLEL_MARGIN_PAGES_THRESHOLD;
    #[cfg(not(feature = "parallel"))]
    let run_sequential = true;

    if run_sequential {
        let mut entry_strings: HashMap<String, String> = HashMap::new();
        let mut entry_running: HashMap<String, BlockNode> = HashMap::new();
        let mut current_display_page: i32 = 0;

        for (page_idx, page) in pages.iter_mut().enumerate() {
            let resolved =
                style_tree.resolve_page(page.page_number, page.page_name.as_deref(), page.is_blank);

            let elem_reset = tracking
                .page_counter_resets
                .get(page_idx)
                .copied()
                .flatten();
            if let Some(reset_val) = elem_reset.or(resolved.page_counter_reset) {
                current_display_page = reset_val;
            } else {
                current_display_page += 1;
            }

            let prepress = crate::PrepressSettings {
                bleed: resolved.bleed.effective(resolved.marks),
                marks: resolved.marks,
                background_cmyk: resolved.cmyk_background_color,
            };
            page.prepress = prepress;
            push_page_background(page, resolved.background_color, prepress);

            let page_strings = tracking
                .string_events
                .get(page_idx)
                .map_or(&[][..], Vec::as_slice);
            let page_running = tracking
                .running_events
                .get(page_idx)
                .map_or(&[][..], Vec::as_slice);

            if !resolved.margin_boxes.is_empty() {
                let eval_cx = PageEvalContext {
                    display_page: current_display_page,
                    total_pages,
                    entry_strings: &entry_strings,
                    page_strings,
                    entry_running: &entry_running,
                    page_running,
                };

                let mut margin_frags = layout_page_margin_boxes(
                    page.style,
                    &resolved.margin_boxes,
                    &eval_cx,
                    font_cx,
                    layout_cx,
                );
                page.fragments.append(&mut margin_frags);
            }

            for ev in page_strings {
                entry_strings.insert(ev.name.clone(), ev.value.clone());
            }
            for ev in page_running {
                entry_running.insert(ev.name.clone(), ev.block.clone());
            }
        }
        #[cfg(feature = "parallel")]
        return;
    }

    // Parallel path for multi-page documents: precompute sequential page-entry state in O(pages),
    // then shape and lay out every page's margin boxes concurrently with Rayon.
    #[cfg(feature = "parallel")]
    {
        let mut entry_strings: HashMap<String, String> = HashMap::new();
        let mut entry_running: HashMap<String, BlockNode> = HashMap::new();
        let mut current_display_page: i32 = 0;
        let mut jobs = Vec::with_capacity(pages.len());

        for (page_idx, page) in pages.iter().enumerate() {
            let resolved =
                style_tree.resolve_page(page.page_number, page.page_name.as_deref(), page.is_blank);

            let elem_reset = tracking
                .page_counter_resets
                .get(page_idx)
                .copied()
                .flatten();
            if let Some(reset_val) = elem_reset.or(resolved.page_counter_reset) {
                current_display_page = reset_val;
            } else {
                current_display_page += 1;
            }

            let prepress = crate::PrepressSettings {
                bleed: resolved.bleed.effective(resolved.marks),
                marks: resolved.marks,
                background_cmyk: resolved.cmyk_background_color,
            };

            jobs.push(PageMarginJob {
                page_idx,
                page_style: page.style,
                background_color: resolved.background_color,
                prepress,
                margin_boxes: resolved.margin_boxes,
                display_page: current_display_page,
                entry_strings: entry_strings.clone(),
                entry_running: entry_running.clone(),
            });

            if let Some(page_strings) = tracking.string_events.get(page_idx) {
                for ev in page_strings {
                    entry_strings.insert(ev.name.clone(), ev.value.clone());
                }
            }
            if let Some(page_running) = tracking.running_events.get(page_idx) {
                for ev in page_running {
                    entry_running.insert(ev.name.clone(), ev.block.clone());
                }
            }
        }

        let threads = rayon::current_num_threads().max(1);
        let chunk_size = (jobs.len() / (threads * 2)).max(8);
        let chunk_results: Vec<Vec<Vec<Fragment>>> = jobs
            .par_chunks(chunk_size)
            .map(|chunk| {
                worker_sync.with_contexts(|fc, lc| {
                    chunk
                        .iter()
                        .map(|job| {
                            if job.margin_boxes.is_empty() {
                                return Vec::new();
                            }
                            let page_strings = tracking
                                .string_events
                                .get(job.page_idx)
                                .map_or(&[][..], Vec::as_slice);
                            let page_running = tracking
                                .running_events
                                .get(job.page_idx)
                                .map_or(&[][..], Vec::as_slice);
                            let eval_cx = PageEvalContext {
                                display_page: job.display_page,
                                total_pages,
                                entry_strings: &job.entry_strings,
                                page_strings,
                                entry_running: &job.entry_running,
                                page_running,
                            };
                            layout_page_margin_boxes(
                                job.page_style,
                                &job.margin_boxes,
                                &eval_cx,
                                fc,
                                lc,
                            )
                        })
                        .collect()
                })
            })
            .collect();
        let mut per_page_frags = Vec::with_capacity(jobs.len());
        for chunk in chunk_results {
            per_page_frags.extend(chunk);
        }

        for ((page, job), mut margin_frags) in pages.iter_mut().zip(jobs).zip(per_page_frags) {
            page.prepress = job.prepress;
            push_page_background(page, job.background_color, job.prepress);
            page.fragments.append(&mut margin_frags);
        }
    }
}

/// Prepared content for one generated margin box prior to edge-strip dimension allocation.
enum PreparedMarginContent<'a> {
    Text(String),
    Running(&'a BlockNode),
}

struct PreparedMarginBox<'a> {
    mb: &'a MarginBoxStyle,
    content: PreparedMarginContent<'a>,
    min_outer_w: f32,
    max_outer_w: f32,
}

fn prepare_margin_box<'a>(
    mb: &'a MarginBoxStyle,
    eval_cx: &'a PageEvalContext<'a>,
    edge_total_w: f32,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
) -> Option<PreparedMarginBox<'a>> {
    let ContentValue::Items(items) = &mb.style.content else {
        return None;
    };

    let bw = mb.style.borders.widths();
    let h_chrome = mb.style.margin.horizontal().raw()
        + bw.horizontal().raw()
        + mb.style.padding.horizontal().raw();

    if let Some(block) = eval_cx.find_running_element(items) {
        let (min_w, max_w) = measure_block_intrinsic_widths(block, font_cx, layout_cx);
        let (min_outer_w, max_outer_w) =
            apply_explicit_width(&mb.style, edge_total_w, min_w, max_w, h_chrome);
        return Some(PreparedMarginBox {
            mb,
            content: PreparedMarginContent::Running(block),
            min_outer_w,
            max_outer_w,
        });
    }

    // If `content` was an `element(...)` whose running element is absent (e.g. `first-except`), skip.
    if items
        .iter()
        .any(|it| matches!(it, ContentItem::ElementRef { .. }))
    {
        return None;
    }

    let text = eval_cx.eval_text_items(items);
    let inline_items = vec![InlineItem::Text {
        text: text.clone(),
        style: mb.style.clone(),
        preserve_whitespace: false,
        decorations: ActiveDecorations::default().merge_with(
            mb.style.text_decoration,
            mb.style.color,
            1.0,
        ),
        inline_opacity: 1.0,
        link_href: None,
        struct_node: None,
        link_struct_node: None,
    }];
    let prepared = PreparedInline::prepare(&inline_items, &mb.style, font_cx, layout_cx);
    let (min_w, max_w) = prepared.content_widths();
    let (min_outer_w, max_outer_w) =
        apply_explicit_width(&mb.style, edge_total_w, min_w, max_w, h_chrome);

    Some(PreparedMarginBox {
        mb,
        content: PreparedMarginContent::Text(text),
        min_outer_w,
        max_outer_w,
    })
}

fn apply_explicit_width(
    style: &charta_css::ComputedStyle,
    reference_w: f32,
    min_content: f32,
    max_content: f32,
    h_chrome: f32,
) -> (f32, f32) {
    if let Some(spec) = style.width.resolve(Pt(reference_w)) {
        let bw = style.borders.widths();
        let outer = match style.box_sizing {
            BoxSizing::BorderBox => spec.raw() + style.margin.horizontal().raw(),
            BoxSizing::ContentBox => {
                spec.raw()
                    + style.margin.horizontal().raw()
                    + bw.horizontal().raw()
                    + style.padding.horizontal().raw()
            }
        };
        (outer.max(0.0), outer.max(0.0))
    } else {
        (min_content + h_chrome, max_content + h_chrome)
    }
}

#[allow(clippy::too_many_lines)]
fn layout_page_margin_boxes(
    page_style: PageStyle,
    margin_boxes: &[MarginBoxStyle],
    eval_cx: &PageEvalContext<'_>,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
) -> Vec<Fragment> {
    let mut out = Vec::new();
    let pw = page_style.size.width.raw();
    let ph = page_style.size.height.raw();
    let mt = page_style.margin.top.raw().max(0.0);
    let mr = page_style.margin.right.raw().max(0.0);
    let mb = page_style.margin.bottom.raw().max(0.0);
    let ml = page_style.margin.left.raw().max(0.0);
    let content_w = (pw - ml - mr).max(0.0);
    let content_h = (ph - mt - mb).max(0.0);

    let find = |kind: MarginBoxKind| margin_boxes.iter().find(|b| b.kind == kind);

    // 1. Four fixed corner margin boxes.
    let corners = [
        (
            MarginBoxKind::TopLeftCorner,
            Rect {
                x: Pt::ZERO,
                y: Pt::ZERO,
                width: Pt(ml),
                height: Pt(mt),
            },
        ),
        (
            MarginBoxKind::TopRightCorner,
            Rect {
                x: Pt(pw - mr),
                y: Pt::ZERO,
                width: Pt(mr),
                height: Pt(mt),
            },
        ),
        (
            MarginBoxKind::BottomLeftCorner,
            Rect {
                x: Pt::ZERO,
                y: Pt(ph - mb),
                width: Pt(ml),
                height: Pt(mb),
            },
        ),
        (
            MarginBoxKind::BottomRightCorner,
            Rect {
                x: Pt(pw - mr),
                y: Pt(ph - mb),
                width: Pt(mr),
                height: Pt(mb),
            },
        ),
    ];
    for (kind, rect) in corners {
        if rect.width.raw() > 0.0
            && rect.height.raw() > 0.0
            && let Some(style) = find(kind)
            && let Some(prep) =
                prepare_margin_box(style, eval_cx, rect.width.raw(), font_cx, layout_cx)
        {
            render_margin_box_into(&prep, rect, font_cx, layout_cx, &mut out);
        }
    }

    // 2. Top edge strip (`@top-left`, `@top-center`, `@top-right`).
    if mt > 0.0 && content_w > 0.0 {
        layout_horizontal_edge(
            ml,
            0.0,
            content_w,
            mt,
            [
                find(MarginBoxKind::TopLeft),
                find(MarginBoxKind::TopCenter),
                find(MarginBoxKind::TopRight),
            ],
            eval_cx,
            font_cx,
            layout_cx,
            &mut out,
        );
    }

    // 3. Bottom edge strip (`@bottom-left`, `@bottom-center`, `@bottom-right`).
    if mb > 0.0 && content_w > 0.0 {
        layout_horizontal_edge(
            ml,
            ph - mb,
            content_w,
            mb,
            [
                find(MarginBoxKind::BottomLeft),
                find(MarginBoxKind::BottomCenter),
                find(MarginBoxKind::BottomRight),
            ],
            eval_cx,
            font_cx,
            layout_cx,
            &mut out,
        );
    }

    // 4. Left edge strip (`@left-top`, `@left-middle`, `@left-bottom`).
    if ml > 0.0 && content_h > 0.0 {
        layout_vertical_edge(
            0.0,
            mt,
            ml,
            content_h,
            [
                find(MarginBoxKind::LeftTop),
                find(MarginBoxKind::LeftMiddle),
                find(MarginBoxKind::LeftBottom),
            ],
            eval_cx,
            font_cx,
            layout_cx,
            &mut out,
        );
    }

    // 5. Right edge strip (`@right-top`, `@right-middle`, `@right-bottom`).
    if mr > 0.0 && content_h > 0.0 {
        layout_vertical_edge(
            pw - mr,
            mt,
            mr,
            content_h,
            [
                find(MarginBoxKind::RightTop),
                find(MarginBoxKind::RightMiddle),
                find(MarginBoxKind::RightBottom),
            ],
            eval_cx,
            font_cx,
            layout_cx,
            &mut out,
        );
    }

    out
}

/// Allocates horizontal widths for `(left, center, right)` per CSS Paged Media Level 3 §5.2.2
/// so `@*-center` stays centered whenever space permits and boxes never collide.
#[allow(clippy::too_many_arguments)]
fn layout_horizontal_edge(
    strip_x: f32,
    strip_y: f32,
    total_w: f32,
    strip_h: f32,
    boxes: [Option<&MarginBoxStyle>; 3],
    eval_cx: &PageEvalContext<'_>,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
    out: &mut Vec<Fragment>,
) {
    let left = boxes[0].and_then(|b| prepare_margin_box(b, eval_cx, total_w, font_cx, layout_cx));
    let center = boxes[1].and_then(|b| prepare_margin_box(b, eval_cx, total_w, font_cx, layout_cx));
    let right = boxes[2].and_then(|b| prepare_margin_box(b, eval_cx, total_w, font_cx, layout_cx));

    let slots = allocate_three_slots(
        total_w,
        left.as_ref().map(|p| (p.min_outer_w, p.max_outer_w)),
        center.as_ref().map(|p| (p.min_outer_w, p.max_outer_w)),
        right.as_ref().map(|p| (p.min_outer_w, p.max_outer_w)),
    );

    if let (Some(prep), Some((ox, w))) = (left, slots[0]) {
        render_margin_box_into(
            &prep,
            Rect {
                x: Pt(strip_x + ox),
                y: Pt(strip_y),
                width: Pt(w),
                height: Pt(strip_h),
            },
            font_cx,
            layout_cx,
            out,
        );
    }
    if let (Some(prep), Some((ox, w))) = (center, slots[1]) {
        render_margin_box_into(
            &prep,
            Rect {
                x: Pt(strip_x + ox),
                y: Pt(strip_y),
                width: Pt(w),
                height: Pt(strip_h),
            },
            font_cx,
            layout_cx,
            out,
        );
    }
    if let (Some(prep), Some((ox, w))) = (right, slots[2]) {
        render_margin_box_into(
            &prep,
            Rect {
                x: Pt(strip_x + ox),
                y: Pt(strip_y),
                width: Pt(w),
                height: Pt(strip_h),
            },
            font_cx,
            layout_cx,
            out,
        );
    }
}

/// Allocates vertical heights for `(top, middle, bottom)` along left/right page margins.
#[allow(clippy::too_many_arguments)]
fn layout_vertical_edge(
    strip_x: f32,
    strip_y: f32,
    strip_w: f32,
    total_h: f32,
    boxes: [Option<&MarginBoxStyle>; 3],
    eval_cx: &PageEvalContext<'_>,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
    out: &mut Vec<Fragment>,
) {
    let top = boxes[0].and_then(|b| prepare_margin_box(b, eval_cx, strip_w, font_cx, layout_cx));
    let mid = boxes[1].and_then(|b| prepare_margin_box(b, eval_cx, strip_w, font_cx, layout_cx));
    let bot = boxes[2].and_then(|b| prepare_margin_box(b, eval_cx, strip_w, font_cx, layout_cx));

    let measure_h = |p: &PreparedMarginBox<'_>,
                     fc: &mut ParleyFontContext,
                     lc: &mut LayoutContext<TextBrush>|
     -> (f32, f32) {
        let h = measure_margin_box_height(p, strip_w, fc, lc);
        (h, h)
    };

    let t_sz = top.as_ref().map(|p| measure_h(p, font_cx, layout_cx));
    let m_sz = mid.as_ref().map(|p| measure_h(p, font_cx, layout_cx));
    let b_sz = bot.as_ref().map(|p| measure_h(p, font_cx, layout_cx));
    let slots = allocate_three_slots(total_h, t_sz, m_sz, b_sz);

    if let (Some(prep), Some((oy, h))) = (top, slots[0]) {
        render_margin_box_into(
            &prep,
            Rect {
                x: Pt(strip_x),
                y: Pt(strip_y + oy),
                width: Pt(strip_w),
                height: Pt(h),
            },
            font_cx,
            layout_cx,
            out,
        );
    }
    if let (Some(prep), Some((oy, h))) = (mid, slots[1]) {
        render_margin_box_into(
            &prep,
            Rect {
                x: Pt(strip_x),
                y: Pt(strip_y + oy),
                width: Pt(strip_w),
                height: Pt(h),
            },
            font_cx,
            layout_cx,
            out,
        );
    }
    if let (Some(prep), Some((oy, h))) = (bot, slots[2]) {
        render_margin_box_into(
            &prep,
            Rect {
                x: Pt(strip_x),
                y: Pt(strip_y + oy),
                width: Pt(strip_w),
                height: Pt(h),
            },
            font_cx,
            layout_cx,
            out,
        );
    }
}

/// Computes `(offset, size)` for up to 3 slots `(start, center, end)` inside `total` extent.
fn allocate_three_slots(
    total: f32,
    start: Option<(f32, f32)>,
    center: Option<(f32, f32)>,
    end: Option<(f32, f32)>,
) -> [Option<(f32, f32)>; 3] {
    match (start, center, end) {
        (None, None, None) => [None, None, None],
        (Some(_), None, None) => [Some((0.0, total)), None, None],
        (None, Some(_), None) => [None, Some((0.0, total)), None],
        (None, None, Some(_)) => [None, None, Some((0.0, total))],
        (Some((l_min, l_max)), None, Some((r_min, r_max))) => {
            let (lw, rw) = distribute_two(total, l_min, l_max, r_min, r_max);
            [Some((0.0, lw)), None, Some((total - rw, rw))]
        }
        (l_opt, Some((c_min, c_max)), r_opt) => {
            let side_max = l_opt
                .map_or(0.0, |(_, m)| m)
                .max(r_opt.map_or(0.0, |(_, m)| m));
            let side_min = l_opt
                .map_or(0.0, |(m, _)| m)
                .max(r_opt.map_or(0.0, |(m, _)| m));

            // Keep center symmetrically centered per CSS Paged Media §5.2.2!
            let cw = if c_max + 2.0 * side_max <= total {
                c_max.max(1.0).min(total)
            } else if c_min + 2.0 * side_min <= total {
                let slack = total - (c_min + 2.0 * side_min);
                let extra_needed = (c_max - c_min) + 2.0 * (side_max - side_min);
                if extra_needed > 0.0 {
                    c_min + slack * ((c_max - c_min) / extra_needed)
                } else {
                    c_min
                }
            } else {
                let denom = (c_min + 2.0 * side_min).max(1.0);
                total * (c_min / denom)
            };

            let cw = cw.clamp(0.0, total);
            let side_w = ((total - cw) * 0.5).max(0.0);
            let c_off = side_w;
            [
                l_opt.map(|_| (0.0, side_w)),
                Some((c_off, cw)),
                r_opt.map(|_| (total - side_w, side_w)),
            ]
        }
    }
}

fn distribute_two(total: f32, a_min: f32, a_max: f32, b_min: f32, b_max: f32) -> (f32, f32) {
    if a_max + b_max <= total {
        let extra = (total - a_max - b_max) * 0.5;
        return (a_max + extra, b_max + extra);
    }
    if a_min + b_min <= total {
        let slack = total - a_min - b_min;
        let denom = ((a_max - a_min) + (b_max - b_min)).max(1.0);
        let aw = a_min + slack * ((a_max - a_min) / denom);
        return (aw, (total - aw).max(0.0));
    }
    let denom = (a_min + b_min).max(1.0);
    let aw = total * (a_min / denom);
    (aw, (total - aw).max(0.0))
}

fn measure_margin_box_height(
    prep: &PreparedMarginBox<'_>,
    width: f32,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
) -> f32 {
    let style = &prep.mb.style;
    let bw = style.borders.widths();
    let content_w = (width
        - style.margin.horizontal().raw()
        - bw.horizontal().raw()
        - style.padding.horizontal().raw())
    .max(1.0);
    let v_chrome =
        style.margin.vertical().raw() + bw.vertical().raw() + style.padding.vertical().raw();

    match &prep.content {
        PreparedMarginContent::Text(text) => {
            let items = vec![InlineItem::Text {
                text: text.clone(),
                style: style.clone(),
                preserve_whitespace: false,
                decorations: ActiveDecorations::default().merge_with(
                    style.text_decoration,
                    style.color,
                    1.0,
                ),
                inline_opacity: 1.0,
                link_href: None,
                struct_node: None,
                link_struct_node: None,
            }];
            let lines = shape_inline_items(&items, style, Pt(content_w), font_cx, layout_cx);
            let h: f32 = lines.iter().map(|l| l.height.raw()).sum();
            h + v_chrome
        }
        PreparedMarginContent::Running(block) => {
            let (h, _) = layout_unpaginated_children(
                &[BlockChild::Block((*block).clone())],
                Pt::ZERO,
                Pt(content_w),
                font_cx,
                layout_cx,
            );
            h + v_chrome
        }
    }
}

fn margin_box_artifact_kind(kind: MarginBoxKind) -> ArtifactKind {
    match kind {
        MarginBoxKind::TopLeftCorner
        | MarginBoxKind::TopLeft
        | MarginBoxKind::TopCenter
        | MarginBoxKind::TopRight
        | MarginBoxKind::TopRightCorner => ArtifactKind::Header,
        MarginBoxKind::BottomLeftCorner
        | MarginBoxKind::BottomLeft
        | MarginBoxKind::BottomCenter
        | MarginBoxKind::BottomRight
        | MarginBoxKind::BottomRightCorner => ArtifactKind::Footer,
        MarginBoxKind::LeftTop
        | MarginBoxKind::LeftMiddle
        | MarginBoxKind::LeftBottom
        | MarginBoxKind::RightTop
        | MarginBoxKind::RightMiddle
        | MarginBoxKind::RightBottom => ArtifactKind::PaginationOther,
    }
}

fn render_margin_box_into(
    prep: &PreparedMarginBox<'_>,
    outer_rect: Rect,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
    out: &mut Vec<Fragment>,
) {
    let artifact_kind = margin_box_artifact_kind(prep.mb.kind);
    let artifact_tag = FragmentTag::Artifact(artifact_kind);
    let style = &prep.mb.style;
    let bw = style.borders.widths();

    let border_rect = Rect {
        x: Pt(outer_rect.x.raw() + style.margin.left.raw()),
        y: Pt(outer_rect.y.raw() + style.margin.top.raw()),
        width: Pt((outer_rect.width.raw() - style.margin.horizontal().raw()).max(0.0)),
        height: Pt((outer_rect.height.raw() - style.margin.vertical().raw()).max(0.0)),
    };
    if border_rect.width.raw() <= 0.0 || border_rect.height.raw() <= 0.0 {
        return;
    }

    let bg_layers = resolve_background_layers(style, crate::resources::AssetContext::default());
    if style.visibility == charta_css::Visibility::Visible && has_visible_box(style, &bg_layers) {
        out.push(Fragment {
            rect: border_rect,
            kind: FragmentKind::Box {
                background: style.background_color,
                background_layers: bg_layers,
                borders: style.borders,
                border_radius: style.border_radius,
                box_shadows: style.box_shadows.clone(),
            },
            tag: artifact_tag,
        });
    }

    let content_x = Pt(border_rect.x.raw() + bw.left.raw() + style.padding.left.raw());
    let content_y = border_rect.y.raw() + bw.top.raw() + style.padding.top.raw();
    let content_w = Pt((border_rect.width.raw()
        - bw.horizontal().raw()
        - style.padding.horizontal().raw())
    .max(1.0));
    let content_h =
        (border_rect.height.raw() - bw.vertical().raw() - style.padding.vertical().raw()).max(0.0);

    match &prep.content {
        PreparedMarginContent::Text(text) => {
            if text.is_empty() {
                return;
            }
            let items = vec![InlineItem::Text {
                text: text.clone(),
                style: style.clone(),
                preserve_whitespace: false,
                decorations: ActiveDecorations::default().merge_with(
                    style.text_decoration,
                    style.color,
                    1.0,
                ),
                inline_opacity: 1.0,
                link_href: None,
                struct_node: None,
                link_struct_node: None,
            }];
            let lines = shape_inline_items(&items, style, content_w, font_cx, layout_cx);
            if lines.is_empty() {
                return;
            }
            let text_h: f32 = lines.iter().map(|l| l.height.raw()).sum();
            let offset_y = vertical_align_offset(style.vertical_align, content_h, text_h);
            let mut cursor_y = content_y + offset_y;
            for line in lines {
                out.push(Fragment {
                    rect: Rect {
                        x: content_x,
                        y: Pt(cursor_y),
                        width: content_w,
                        height: line.height,
                    },
                    kind: FragmentKind::TextLine {
                        runs: line.runs,
                        baseline: line.baseline,
                    },
                    tag: artifact_tag,
                });
                cursor_y += line.height.raw();
            }
        }
        PreparedMarginContent::Running(block) => {
            let (inner_h, mut frags) = layout_unpaginated_children(
                &[BlockChild::Block((*block).clone())],
                content_x,
                content_w,
                font_cx,
                layout_cx,
            );
            let offset_y = vertical_align_offset(style.vertical_align, content_h, inner_h);
            translate_fragments(&mut frags, 0.0, content_y + offset_y);
            mark_fragments_as_artifact(&mut frags, artifact_kind);
            out.extend(frags);
        }
    }
}

fn vertical_align_offset(align: VerticalAlign, container_h: f32, content_h: f32) -> f32 {
    let slack = (container_h - content_h).max(0.0);
    match align {
        VerticalAlign::Top
        | VerticalAlign::Baseline
        | VerticalAlign::Super
        | VerticalAlign::Sub => 0.0,
        VerticalAlign::Middle => slack * 0.5,
        VerticalAlign::Bottom => slack,
    }
}

/// Extracts clickable link rectangles from shaped text runs and explicit block/image links,
/// resolving `#id` fragment targets against `anchor_map` into internal PDF destinations.
pub(crate) fn extract_page_links_and_resolve(
    pages: &mut [PageFragment],
    explicit_links: &[(usize, Rect, String, Option<StructNodeId>)],
    anchor_map: &HashMap<String, (usize, Pt, Pt)>,
    struct_tree: &StructTree,
) {
    for (page_idx, page) in pages.iter_mut().enumerate() {
        for frag in &page.fragments {
            if let FragmentKind::TextLine { runs, .. } = &frag.kind {
                // Merge adjacent runs on the same line that share an identical `(href, link_struct_node)`.
                let mut current: Option<(String, Option<StructNodeId>, String, f32, f32)> = None;
                for run in runs {
                    if run.visible
                        && let Some(href) = &run.link_href
                    {
                        let rx0 = frag.rect.x.raw() + run.x_offset.raw();
                        let rx1 = rx0 + run.advance.raw();
                        match &mut current {
                            Some((cur_href, cur_sn, cur_text, _x0, x1))
                                if cur_href == href && *cur_sn == run.link_struct_node =>
                            {
                                *x1 = x1.max(rx1);
                                cur_text.push_str(&run.text);
                            }
                            other => {
                                if let Some((prev_href, prev_sn, prev_text, px0, px1)) =
                                    other.take()
                                {
                                    push_resolved_link(
                                        &mut page.links,
                                        Rect {
                                            x: Pt(px0),
                                            y: frag.rect.y,
                                            width: Pt((px1 - px0).max(0.0)),
                                            height: frag.rect.height,
                                        },
                                        &prev_href,
                                        prev_sn,
                                        Some(&prev_text),
                                        anchor_map,
                                        struct_tree,
                                    );
                                }
                                *other = Some((
                                    href.clone(),
                                    run.link_struct_node,
                                    run.text.clone(),
                                    rx0,
                                    rx1,
                                ));
                            }
                        }
                    } else if let Some((prev_href, prev_sn, prev_text, px0, px1)) = current.take() {
                        push_resolved_link(
                            &mut page.links,
                            Rect {
                                x: Pt(px0),
                                y: frag.rect.y,
                                width: Pt((px1 - px0).max(0.0)),
                                height: frag.rect.height,
                            },
                            &prev_href,
                            prev_sn,
                            Some(&prev_text),
                            anchor_map,
                            struct_tree,
                        );
                    }
                }
                if let Some((prev_href, prev_sn, prev_text, px0, px1)) = current {
                    push_resolved_link(
                        &mut page.links,
                        Rect {
                            x: Pt(px0),
                            y: frag.rect.y,
                            width: Pt((px1 - px0).max(0.0)),
                            height: frag.rect.height,
                        },
                        &prev_href,
                        prev_sn,
                        Some(&prev_text),
                        anchor_map,
                        struct_tree,
                    );
                }
            }
        }

        for (p_idx, rect, href, struct_node) in explicit_links {
            if *p_idx == page_idx {
                push_resolved_link(
                    &mut page.links,
                    *rect,
                    href,
                    *struct_node,
                    None,
                    anchor_map,
                    struct_tree,
                );
            }
        }
    }
}

fn push_resolved_link(
    out: &mut Vec<LinkAnnotation>,
    rect: Rect,
    href: &str,
    struct_node: Option<StructNodeId>,
    fallback_text: Option<&str>,
    anchor_map: &HashMap<String, (usize, Pt, Pt)>,
    struct_tree: &StructTree,
) {
    let trimmed = href.trim();
    if trimmed.is_empty() || rect.width.raw() <= 0.0 || rect.height.raw() <= 0.0 {
        return;
    }

    let resolved_alt = struct_node
        .and_then(|sid| struct_tree.get(sid))
        .and_then(|node| match &node.role {
            StructRole::Link { alt_text, .. } if !alt_text.is_empty() => Some(alt_text.clone()),
            _ => None,
        })
        .or_else(|| fallback_text.map(collapse_ws).filter(|t| !t.is_empty()));

    if let Some(fragment_id) = trimmed.strip_prefix('#') {
        if let Some(&(target_page, tx, ty)) = anchor_map.get(fragment_id) {
            out.push(LinkAnnotation {
                rect,
                target: LinkTarget::Internal {
                    page_index: target_page,
                    x: tx,
                    y: ty,
                    anchor: Some(fragment_id.to_owned()),
                },
                alt_text: resolved_alt.or_else(|| Some(format!("Jump to {fragment_id}"))),
                struct_node,
            });
        }
    } else {
        out.push(LinkAnnotation {
            rect,
            target: LinkTarget::Uri(trimmed.to_owned()),
            alt_text: resolved_alt.or_else(|| Some(trimmed.to_owned())),
            struct_node,
        });
    }
}
