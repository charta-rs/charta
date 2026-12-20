//! Inline formatting context (IFC) shaping and line-breaking via `parley` + `fontique`.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;

use charta_css::{
    Color, ComputedStyle, FontStyle as CssFontStyle, OverflowWrap as CssOverflowWrap, Pt,
    TextAlign, TextDecoration, TextDecorationStyle, TextDecorationThickness, TextIndent,
    TextTransform, Visibility, WhiteSpace, WordBreak as CssWordBreak,
};
use parley::{
    Alignment, AlignmentOptions, FontContext as ParleyFontContext, FontFamily, FontFamilyName,
    FontStyle as ParleyFontStyle, FontWeight, GenericFamily, IndentOptions, Layout, LayoutContext,
    LineHeight, OverflowWrap as ParleyOverflowWrap, TextStyle, TextWrapMode, WhiteSpaceCollapse,
    WordBreak as ParleyWordBreak,
};

use crate::{
    FontRef, RunDecorationLine, RunDecorations, ShapedGlyph, ShapedGlyphRun, ShapedLine,
    StructNodeId,
};

/// One propagating decoration specification inherited across inline descendants.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct DecorationSpec {
    pub style: TextDecorationStyle,
    pub color: Color,
    pub thickness: TextDecorationThickness,
}

/// Active text-decoration lines accumulated from ancestors + current element.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct ActiveDecorations {
    pub underline: Option<DecorationSpec>,
    pub overline: Option<DecorationSpec>,
    pub line_through: Option<DecorationSpec>,
}

impl ActiveDecorations {
    #[must_use]
    pub(crate) const fn is_empty(self) -> bool {
        self.underline.is_none() && self.overline.is_none() && self.line_through.is_none()
    }

    /// Merges an element's own [`TextDecoration`] onto active ancestor decorations,
    /// binding `currentColor` to `elem_color` per CSS Text Decoration Level 3.
    #[must_use]
    pub(crate) fn merge_with(self, dec: TextDecoration, elem_color: Color, opacity: f32) -> Self {
        if dec.line.is_none() {
            return self;
        }
        let color = apply_alpha_scale(dec.color.unwrap_or(elem_color), opacity);
        let spec = DecorationSpec {
            style: dec.style,
            color,
            thickness: dec.thickness,
        };
        Self {
            underline: if dec.line.underline {
                Some(spec)
            } else {
                self.underline
            },
            overline: if dec.line.overline {
                Some(spec)
            } else {
                self.overline
            },
            line_through: if dec.line.line_through {
                Some(spec)
            } else {
                self.line_through
            },
        }
    }
}

fn apply_alpha_scale(color: Color, scale: f32) -> Color {
    if scale >= 1.0 {
        return color;
    }
    let a = (f32::from(color.a) * scale.clamp(0.0, 1.0)).round() as u8;
    Color::rgba(color.r, color.g, color.b, a)
}

/// Brush payload attached to `parley` style spans.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TextBrush {
    pub color: Color,
    /// `0` = no link; `n >= 1` indexes `link_table[n - 1]`.
    pub link_id: u32,
    /// `0` = no decorations; `n >= 1` indexes `decorations_table[n - 1]`.
    pub decorations_id: u32,
    /// Whether this span is visually painted (`false` for `visibility: hidden`).
    pub visible: bool,
    pub struct_node: Option<StructNodeId>,
    pub link_struct_node: Option<StructNodeId>,
}

impl Default for TextBrush {
    fn default() -> Self {
        Self {
            color: Color::BLACK,
            link_id: 0,
            decorations_id: 0,
            visible: true,
            struct_node: None,
            link_struct_node: None,
        }
    }
}

/// An item in a block's inline formatting context.
#[derive(Debug, Clone)]
pub(crate) enum InlineItem {
    /// A literal text run styled with its owning element's [`ComputedStyle`].
    Text {
        text: String,
        style: ComputedStyle,
        preserve_whitespace: bool,
        decorations: ActiveDecorations,
        inline_opacity: f32,
        link_href: Option<String>,
        struct_node: Option<StructNodeId>,
        link_struct_node: Option<StructNodeId>,
    },
    /// An explicit `<br>` hard line break.
    LineBreak { style: ComputedStyle },
}

/// A shaped (pre-line-break) inline formatting context that can report its
/// intrinsic `(min_content, max_content)` widths and then break lines at a
/// resolved width without repeating OpenType shaping.
pub(crate) struct PreparedInline {
    layout: Layout<TextBrush>,
    text: String,
    link_table: Vec<String>,
    decorations_table: Vec<ActiveDecorations>,
    text_indent: TextIndent,
    empty: bool,
}

impl PreparedInline {
    /// Shapes `items` once into a reusable `parley::Layout`.
    pub(crate) fn prepare(
        items: &[InlineItem],
        block_style: &ComputedStyle,
        font_cx: &mut ParleyFontContext,
        layout_cx: &mut LayoutContext<TextBrush>,
    ) -> Self {
        Self::prepare_with_indent(items, block_style, true, font_cx, layout_cx)
    }

    /// Shapes `items` once into a reusable `parley::Layout`, optionally applying `block_style.text_indent`.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn prepare_with_indent(
        items: &[InlineItem],
        block_style: &ComputedStyle,
        apply_text_indent: bool,
        font_cx: &mut ParleyFontContext,
        layout_cx: &mut LayoutContext<TextBrush>,
    ) -> Self {
        let text_indent = if apply_text_indent {
            block_style.text_indent.clone()
        } else {
            TextIndent::default()
        };

        if items.is_empty() {
            return Self {
                layout: Layout::new(),
                text: String::new(),
                link_table: Vec::new(),
                decorations_table: Vec::new(),
                text_indent,
                empty: true,
            };
        }

        let root_families = to_parley_families(&block_style.font_family);
        let root_text_style =
            make_text_style(block_style, &root_families, false, 0, 0, 1.0, None, None);

        // `scale = 1.0`, `quantize = false`: PDF output is vector-space points, not pixel-snapped.
        let mut builder = layout_cx.tree_builder(font_cx, 1.0, false, &root_text_style);
        let mut link_table: Vec<String> = Vec::new();
        let mut decorations_table: Vec<ActiveDecorations> = Vec::new();
        let mut any_preserved = false;

        for item in items {
            match item {
                InlineItem::Text {
                    text,
                    style,
                    preserve_whitespace,
                    decorations,
                    inline_opacity,
                    link_href,
                    struct_node,
                    link_struct_node,
                } => {
                    if text.is_empty() {
                        continue;
                    }
                    if *preserve_whitespace || style.white_space.preserves_spaces() {
                        any_preserved = true;
                    }
                    let link_id = if let Some(href) = link_href {
                        if let Some(pos) = link_table.iter().position(|h| h == href) {
                            u32::try_from(pos + 1).unwrap_or(0)
                        } else {
                            link_table.push(href.clone());
                            u32::try_from(link_table.len()).unwrap_or(0)
                        }
                    } else {
                        0
                    };
                    let decorations_id = if decorations.is_empty() {
                        0
                    } else if let Some(pos) =
                        decorations_table.iter().position(|d| d == decorations)
                    {
                        u32::try_from(pos + 1).unwrap_or(0)
                    } else {
                        decorations_table.push(*decorations);
                        u32::try_from(decorations_table.len()).unwrap_or(0)
                    };
                    let families = to_parley_families(&style.font_family);
                    let span_style = make_text_style(
                        style,
                        &families,
                        *preserve_whitespace,
                        link_id,
                        decorations_id,
                        *inline_opacity,
                        *struct_node,
                        *link_struct_node,
                    );
                    let transformed = apply_text_transform(text, style.text_transform);
                    builder.push_style_span(span_style);
                    builder.push_text(&transformed);
                    builder.pop_style_span();
                }
                InlineItem::LineBreak { style } => {
                    let families = to_parley_families(&style.font_family);
                    let mut span_style =
                        make_text_style(style, &families, false, 0, 0, 1.0, None, None);
                    span_style.white_space_collapse = WhiteSpaceCollapse::PreserveBreaks;
                    builder.push_style_span(span_style);
                    builder.push_text("\n");
                    builder.pop_style_span();
                }
            }
        }

        let (mut layout, text) = builder.build();
        if text.is_empty() || (!any_preserved && text.trim().is_empty() && !text.contains('\n')) {
            return Self {
                layout,
                text,
                link_table,
                decorations_table,
                text_indent,
                empty: true,
            };
        }

        let alignment = match block_style.text_align {
            TextAlign::Left => Alignment::Left,
            TextAlign::Right => Alignment::Right,
            TextAlign::Center => Alignment::Center,
            TextAlign::Justify => Alignment::Justify,
        };
        layout.set_alignment(alignment, AlignmentOptions::default());

        Self {
            layout,
            text,
            link_table,
            decorations_table,
            text_indent,
            empty: false,
        }
    }

    /// Returns `(min_content_width, max_content_width)` in PDF points.
    #[must_use]
    pub(crate) fn content_widths(&self) -> (f32, f32) {
        if self.empty {
            return (0.0, 0.0);
        }
        let cw = self.layout.calculate_content_widths();
        let extra = match &self.text_indent {
            TextIndent::Length(pt) => pt.raw().max(0.0),
            TextIndent::Percent(_) | TextIndent::Calc(_) => 0.0,
        };
        ((cw.min + extra).max(0.0), (cw.max + extra).max(0.0))
    }

    /// Breaks and aligns the already-shaped text within `max_width`.
    pub(crate) fn break_lines(&mut self, max_width: Pt) -> Vec<ShapedLine> {
        if self.empty {
            return Vec::new();
        }
        let wrap_width = max_width.raw().max(1.0);
        let indent = self.text_indent.resolve(Pt(wrap_width)).raw();
        self.layout
            .set_text_indent(indent, IndentOptions::default());
        self.layout.break_all_lines(Some(wrap_width));
        extract_shaped_lines(
            &self.layout,
            &self.text,
            &self.link_table,
            &self.decorations_table,
        )
    }
}

fn apply_text_transform(text: &str, transform: TextTransform) -> Cow<'_, str> {
    match transform {
        TextTransform::None => Cow::Borrowed(text),
        TextTransform::Uppercase => Cow::Owned(text.to_uppercase()),
        TextTransform::Lowercase => Cow::Owned(text.to_lowercase()),
        TextTransform::Capitalize => {
            let mut out = String::with_capacity(text.len());
            let mut at_word_start = true;
            for ch in text.chars() {
                if ch.is_alphabetic() {
                    if at_word_start {
                        for uc in ch.to_uppercase() {
                            out.push(uc);
                        }
                        at_word_start = false;
                    } else {
                        out.push(ch);
                    }
                } else {
                    out.push(ch);
                    if ch.is_whitespace() || ch == '-' || ch == '/' {
                        at_word_start = true;
                    }
                }
            }
            Cow::Owned(out)
        }
    }
}

/// Shapes a sequence of [`InlineItem`]s into wrapped, aligned [`ShapedLine`]s within `max_width`.
pub(crate) fn shape_inline_items(
    items: &[InlineItem],
    block_style: &ComputedStyle,
    max_width: Pt,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
) -> Vec<ShapedLine> {
    shape_inline_items_with_indent(items, block_style, true, max_width, font_cx, layout_cx)
}

/// Shapes a sequence of [`InlineItem`]s into wrapped, aligned [`ShapedLine`]s within `max_width`,
/// optionally applying `block_style.text_indent`.
pub(crate) fn shape_inline_items_with_indent(
    items: &[InlineItem],
    block_style: &ComputedStyle,
    apply_text_indent: bool,
    max_width: Pt,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
) -> Vec<ShapedLine> {
    let mut prepared = PreparedInline::prepare_with_indent(
        items,
        block_style,
        apply_text_indent,
        font_cx,
        layout_cx,
    );
    prepared.break_lines(max_width)
}

#[allow(clippy::too_many_arguments)]
fn make_text_style<'a>(
    style: &ComputedStyle,
    families: &'a [FontFamilyName<'a>],
    preserve_whitespace: bool,
    link_id: u32,
    decorations_id: u32,
    inline_opacity: f32,
    struct_node: Option<StructNodeId>,
    link_struct_node: Option<StructNodeId>,
) -> TextStyle<'a, 'static, TextBrush> {
    let (ws_collapse, wrap_mode) = if preserve_whitespace {
        (
            WhiteSpaceCollapse::Preserve,
            if style.white_space.wraps() {
                TextWrapMode::Wrap
            } else {
                TextWrapMode::NoWrap
            },
        )
    } else {
        match style.white_space {
            WhiteSpace::Normal => (WhiteSpaceCollapse::Collapse, TextWrapMode::Wrap),
            WhiteSpace::NoWrap => (WhiteSpaceCollapse::Collapse, TextWrapMode::NoWrap),
            WhiteSpace::Pre => (WhiteSpaceCollapse::Preserve, TextWrapMode::NoWrap),
            WhiteSpace::PreWrap => (WhiteSpaceCollapse::Preserve, TextWrapMode::Wrap),
            WhiteSpace::PreLine => (WhiteSpaceCollapse::PreserveBreaks, TextWrapMode::Wrap),
            WhiteSpace::BreakSpaces => (WhiteSpaceCollapse::BreakSpaces, TextWrapMode::Wrap),
        }
    };

    let overflow_wrap = match style.overflow_wrap {
        CssOverflowWrap::Normal => ParleyOverflowWrap::Normal,
        CssOverflowWrap::BreakWord => ParleyOverflowWrap::BreakWord,
        CssOverflowWrap::Anywhere => ParleyOverflowWrap::Anywhere,
    };

    let word_break = match style.word_break {
        CssWordBreak::Normal => ParleyWordBreak::Normal,
        CssWordBreak::BreakAll => ParleyWordBreak::BreakAll,
        CssWordBreak::KeepAll => ParleyWordBreak::KeepAll,
    };

    let color = apply_alpha_scale(style.color, inline_opacity);

    TextStyle {
        font_family: FontFamily::List(Cow::Borrowed(families)),
        font_size: style.font_size.raw().max(0.1),
        font_weight: FontWeight::new(f32::from(style.font_weight)),
        font_style: match style.font_style {
            CssFontStyle::Normal => ParleyFontStyle::Normal,
            CssFontStyle::Italic => ParleyFontStyle::Italic,
            CssFontStyle::Oblique => ParleyFontStyle::Oblique(None),
        },
        line_height: LineHeight::FontSizeRelative(style.line_height.max(0.5)),
        letter_spacing: style.letter_spacing.raw(),
        brush: TextBrush {
            color,
            link_id,
            decorations_id,
            visible: style.visibility == Visibility::Visible,
            struct_node,
            link_struct_node,
        },
        white_space_collapse: ws_collapse,
        text_wrap_mode: wrap_mode,
        overflow_wrap,
        word_break,
        ..TextStyle::default()
    }
}

fn to_parley_families(families: &[String]) -> Vec<FontFamilyName<'_>> {
    let mut out = Vec::with_capacity(families.len() + 1);
    for family in families {
        let trimmed = family.trim();
        if trimmed.is_empty() {
            continue;
        }
        let name = if trimmed.eq_ignore_ascii_case("sans-serif") {
            FontFamilyName::Generic(GenericFamily::SansSerif)
        } else if trimmed.eq_ignore_ascii_case("serif") {
            FontFamilyName::Generic(GenericFamily::Serif)
        } else if trimmed.eq_ignore_ascii_case("monospace") {
            FontFamilyName::Generic(GenericFamily::Monospace)
        } else if trimmed.eq_ignore_ascii_case("cursive") {
            FontFamilyName::Generic(GenericFamily::Cursive)
        } else if trimmed.eq_ignore_ascii_case("fantasy") {
            FontFamilyName::Generic(GenericFamily::Fantasy)
        } else if trimmed.eq_ignore_ascii_case("system-ui")
            || trimmed.eq_ignore_ascii_case("-apple-system")
            || trimmed.eq_ignore_ascii_case("blinkmacsystemfont")
        {
            FontFamilyName::Generic(GenericFamily::SystemUi)
        } else if trimmed.eq_ignore_ascii_case("ui-sans-serif") {
            FontFamilyName::Generic(GenericFamily::UiSansSerif)
        } else if trimmed.eq_ignore_ascii_case("ui-serif") {
            FontFamilyName::Generic(GenericFamily::UiSerif)
        } else if trimmed.eq_ignore_ascii_case("ui-monospace") {
            FontFamilyName::Generic(GenericFamily::UiMonospace)
        } else {
            FontFamilyName::Named(Cow::Borrowed(trimmed))
        };
        out.push(name);
    }
    if out.is_empty() {
        out.push(FontFamilyName::Generic(GenericFamily::SansSerif));
    }
    out
}

/// Merged visual atom within a shaped run (combines ligature continuation clusters).
struct AtomEntry {
    style_index: u16,
    color: Color,
    link_id: u32,
    decorations_id: u32,
    visible: bool,
    struct_node: Option<StructNodeId>,
    link_struct_node: Option<StructNodeId>,
    text_range: Range<usize>,
    glyphs: Vec<parley::Glyph>,
    advance: f32,
}

/// Converts a laid-out `parley::Layout` into independent [`ShapedLine`]s carrying
/// zero-copy font references and cluster-accurate UTF-8 text ranges for PDF `/ToUnicode`.
fn extract_shaped_lines(
    layout: &Layout<TextBrush>,
    text: &str,
    link_table: &[String],
    decorations_table: &[ActiveDecorations],
) -> Vec<ShapedLine> {
    let mut shaped_lines = Vec::with_capacity(layout.len());

    for line in layout.lines() {
        let metrics = line.metrics();
        let line_top = metrics.block_min_coord;
        let line_height = Pt(metrics.line_height.max(0.0));
        let baseline = Pt((metrics.baseline - line_top).max(0.0));

        let mut runs_out = Vec::new();
        let mut cursor_x = metrics.inline_min_coord + metrics.offset;

        for run in line.runs() {
            extract_run_groups(
                &run,
                text,
                link_table,
                decorations_table,
                baseline,
                &mut cursor_x,
                &mut runs_out,
            );
        }

        shaped_lines.push(ShapedLine {
            height: line_height,
            baseline,
            runs: runs_out,
        });
    }

    shaped_lines
}

fn resolve_thickness(t: TextDecorationThickness, font_metric: f32, font_size: f32) -> f32 {
    let default_t = if font_metric > 0.05 {
        font_metric
    } else {
        (font_size / 16.0).max(0.5)
    };
    match t {
        TextDecorationThickness::Auto | TextDecorationThickness::FromFont => default_t,
        TextDecorationThickness::Length(pt) => pt.raw().max(0.25),
        TextDecorationThickness::Percent(pct) => ((pct / 100.0) * font_size).max(0.25),
    }
}

fn build_run_decorations(
    active: ActiveDecorations,
    font_size: f32,
    ascent: f32,
    underline_offset: f32,
    underline_size: f32,
    strikethrough_offset: f32,
    strikethrough_size: f32,
) -> RunDecorations {
    if active.is_empty() {
        return RunDecorations::default();
    }
    let underline = active.underline.map(|spec| {
        let thickness = resolve_thickness(spec.thickness, underline_size, font_size);
        // `underline_offset` from parley is Y-up (negative below baseline); convert to Y-down.
        let top_below = if underline_offset == 0.0 {
            font_size * 0.12
        } else {
            -underline_offset
        };
        RunDecorationLine {
            style: spec.style,
            color: spec.color,
            thickness: Pt(thickness),
            y_offset: Pt(top_below + thickness * 0.5),
        }
    });
    let overline = active.overline.map(|spec| {
        let thickness = resolve_thickness(spec.thickness, underline_size, font_size);
        let asc = if ascent > 0.0 {
            ascent
        } else {
            font_size * 0.8
        };
        RunDecorationLine {
            style: spec.style,
            color: spec.color,
            thickness: Pt(thickness),
            y_offset: Pt(-asc + thickness * 0.5),
        }
    });
    let line_through = active.line_through.map(|spec| {
        let thickness = resolve_thickness(spec.thickness, strikethrough_size, font_size);
        let above = if strikethrough_offset > 0.0 {
            strikethrough_offset
        } else {
            ascent * 0.45
        };
        RunDecorationLine {
            style: spec.style,
            color: spec.color,
            thickness: Pt(thickness),
            y_offset: Pt(-above + thickness * 0.5),
        }
    });
    RunDecorations {
        underline,
        overline,
        line_through,
    }
}

#[allow(clippy::too_many_lines)]
fn extract_run_groups(
    run: &parley::Run<'_, TextBrush>,
    text: &str,
    link_table: &[String],
    decorations_table: &[ActiveDecorations],
    baseline: Pt,
    cursor_x: &mut f32,
    runs_out: &mut Vec<ShapedGlyphRun>,
) {
    let visual_clusters: Vec<_> = run.visual_clusters().collect();
    if visual_clusters.is_empty() {
        return;
    }

    let font_data = run.font();
    let (arc_bytes, blob_id) = font_data.data.clone().into_raw_parts();
    let variations: Vec<([u8; 4], f32)> = run
        .synthesis()
        .variation_settings()
        .map(|(tag, val)| (tag.to_bytes(), val))
        .collect();
    let font_ref = FontRef {
        id: blob_id,
        data: Arc::clone(&arc_bytes),
        index: font_data.index,
        variations,
    };
    let font_size_f32 = run.font_size();
    let font_size = Pt(font_size_f32);
    let fm = run.font_metrics();
    let atom_entries = merge_visual_atoms(&visual_clusters, run.is_rtl());

    let mut group_start = 0;
    while group_start < atom_entries.len() {
        let group_style = atom_entries[group_start].style_index;
        let group_color = atom_entries[group_start].color;
        let group_link_id = atom_entries[group_start].link_id;
        let group_dec_id = atom_entries[group_start].decorations_id;
        let group_visible = atom_entries[group_start].visible;
        let group_struct_node = atom_entries[group_start].struct_node;
        let group_link_struct_node = atom_entries[group_start].link_struct_node;
        let mut group_end = group_start + 1;
        while group_end < atom_entries.len()
            && atom_entries[group_end].style_index == group_style
            && atom_entries[group_end].link_id == group_link_id
            && atom_entries[group_end].decorations_id == group_dec_id
            && atom_entries[group_end].visible == group_visible
            && atom_entries[group_end].struct_node == group_struct_node
            && atom_entries[group_end].link_struct_node == group_link_struct_node
        {
            group_end += 1;
        }

        let group = &atom_entries[group_start..group_end];
        let run_x = *cursor_x;
        let mut group_advance = 0.0_f32;
        let mut min_byte = usize::MAX;
        let mut max_byte = 0_usize;
        let mut has_glyphs = false;

        for entry in group {
            group_advance += entry.advance;
            if !entry.glyphs.is_empty() {
                has_glyphs = true;
                min_byte = min_byte.min(entry.text_range.start);
                max_byte = max_byte.max(entry.text_range.end);
            }
        }

        if has_glyphs && min_byte <= max_byte && max_byte <= text.len() {
            let slice_start = floor_char_boundary(text, min_byte);
            let slice_end = ceil_char_boundary(text, max_byte);
            let run_text = text[slice_start..slice_end].to_owned();
            let run_text_len = run_text.len();

            let mut shaped_glyphs = Vec::new();
            for entry in group {
                if entry.glyphs.is_empty() {
                    continue;
                }
                let local_start = entry
                    .text_range
                    .start
                    .saturating_sub(slice_start)
                    .min(run_text_len);
                let local_end = entry
                    .text_range
                    .end
                    .saturating_sub(slice_start)
                    .clamp(local_start, run_text_len);
                let local_range = local_start..local_end;

                for g in &entry.glyphs {
                    shaped_glyphs.push(ShapedGlyph {
                        glyph_id: g.id,
                        x_advance: g.advance,
                        x_offset: g.x,
                        y_offset: g.y,
                        text_range: local_range.clone(),
                    });
                }
            }

            if !shaped_glyphs.is_empty() {
                let link_href = if group_link_id > 0 {
                    link_table.get((group_link_id - 1) as usize).cloned()
                } else {
                    None
                };
                let active_dec = if group_dec_id > 0 {
                    decorations_table
                        .get((group_dec_id - 1) as usize)
                        .copied()
                        .unwrap_or_default()
                } else {
                    ActiveDecorations::default()
                };
                let decorations = build_run_decorations(
                    active_dec,
                    font_size_f32,
                    fm.ascent,
                    fm.underline_offset,
                    fm.underline_size,
                    fm.strikethrough_offset,
                    fm.strikethrough_size,
                );
                runs_out.push(ShapedGlyphRun {
                    font: font_ref.clone(),
                    font_size,
                    color: group_color,
                    x_offset: Pt(run_x),
                    baseline_offset: baseline,
                    advance: Pt(group_advance),
                    text: run_text,
                    glyphs: shaped_glyphs,
                    decorations,
                    visible: group_visible,
                    link_href,
                    struct_node: group_struct_node,
                    link_struct_node: group_link_struct_node,
                });
            }
        }

        *cursor_x += group_advance;
        group_start = group_end;
    }
}

fn merge_visual_atoms(
    visual_clusters: &[parley::Cluster<'_, TextBrush>],
    is_rtl: bool,
) -> Vec<AtomEntry> {
    let mut atom_entries = Vec::with_capacity(visual_clusters.len());
    let mut idx = 0;

    while idx < visual_clusters.len() {
        let cluster = visual_clusters[idx];
        let style_index = cluster.style_index();
        let brush = cluster.style().brush;
        let color = brush.color;
        let link_id = brush.link_id;
        let decorations_id = brush.decorations_id;
        let visible = brush.visible;
        let struct_node = brush.struct_node;
        let link_struct_node = brush.link_struct_node;
        let mut byte_start = cluster.text_range().start;
        let mut byte_end = cluster.text_range().end;
        let mut glyphs: Vec<parley::Glyph> = cluster.glyphs().collect();
        let mut advance = cluster.advance();

        if !is_rtl && cluster.is_ligature_start() {
            while idx + 1 < visual_clusters.len()
                && visual_clusters[idx + 1].is_ligature_continuation()
            {
                idx += 1;
                let cont = visual_clusters[idx];
                let r = cont.text_range();
                byte_start = byte_start.min(r.start);
                byte_end = byte_end.max(r.end);
                advance += cont.advance();
            }
        } else if is_rtl && cluster.is_ligature_continuation() {
            while idx + 1 < visual_clusters.len() {
                idx += 1;
                let next_c = visual_clusters[idx];
                let r = next_c.text_range();
                byte_start = byte_start.min(r.start);
                byte_end = byte_end.max(r.end);
                advance += next_c.advance();
                if next_c.is_ligature_start() {
                    glyphs.extend(next_c.glyphs());
                    break;
                }
            }
        }

        let glyph_adv: f32 = glyphs.iter().map(|g| g.advance).sum();
        let effective_advance = if glyphs.is_empty() {
            advance
        } else {
            glyph_adv
        };

        atom_entries.push(AtomEntry {
            style_index,
            color,
            link_id,
            decorations_id,
            visible,
            struct_node,
            link_struct_node,
            text_range: byte_start..byte_end,
            glyphs,
            advance: effective_advance,
        });
        idx += 1;
    }

    atom_entries
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn ceil_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}
