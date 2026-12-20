//! Inline formatting context (IFC) shaping and line-breaking via `parley` + `fontique`.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;

use charta_css::{Color, ComputedStyle, FontStyle as CssFontStyle, Pt, TextAlign, TextTransform};
use parley::{
    Alignment, AlignmentOptions, FontContext as ParleyFontContext, FontFamily, FontFamilyName,
    FontStyle as ParleyFontStyle, FontWeight, GenericFamily, Layout, LayoutContext, LineHeight,
    TextStyle, WhiteSpaceCollapse,
};

use crate::{FontRef, ShapedGlyph, ShapedGlyphRun, ShapedLine, StructNodeId};

/// Brush payload attached to `parley` style spans.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TextBrush {
    pub color: Color,
    /// `0` = no link; `n >= 1` indexes `link_table[n - 1]`.
    pub link_id: u32,
    pub struct_node: Option<StructNodeId>,
    pub link_struct_node: Option<StructNodeId>,
}

impl Default for TextBrush {
    fn default() -> Self {
        Self {
            color: Color::BLACK,
            link_id: 0,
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
        if items.is_empty() {
            return Self {
                layout: Layout::new(),
                text: String::new(),
                link_table: Vec::new(),
                empty: true,
            };
        }

        let root_families = to_parley_families(&block_style.font_family);
        let root_text_style = make_text_style(block_style, &root_families, false, 0, None, None);

        // `scale = 1.0`, `quantize = false`: PDF output is vector-space points, not pixel-snapped.
        let mut builder = layout_cx.tree_builder(font_cx, 1.0, false, &root_text_style);
        let mut link_table: Vec<String> = Vec::new();

        for item in items {
            match item {
                InlineItem::Text {
                    text,
                    style,
                    preserve_whitespace,
                    link_href,
                    struct_node,
                    link_struct_node,
                } => {
                    if text.is_empty() {
                        continue;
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
                    let families = to_parley_families(&style.font_family);
                    let span_style = make_text_style(
                        style,
                        &families,
                        *preserve_whitespace,
                        link_id,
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
                    let mut span_style = make_text_style(style, &families, false, 0, None, None);
                    span_style.white_space_collapse = WhiteSpaceCollapse::PreserveBreaks;
                    builder.push_style_span(span_style);
                    builder.push_text("\n");
                    builder.pop_style_span();
                }
            }
        }

        let (mut layout, text) = builder.build();
        if text.trim().is_empty() && !text.contains('\n') {
            return Self {
                layout,
                text,
                link_table,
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
        (cw.min.max(0.0), cw.max.max(0.0))
    }

    /// Breaks and aligns the already-shaped text within `max_width`.
    pub(crate) fn break_lines(&mut self, max_width: Pt) -> Vec<ShapedLine> {
        if self.empty {
            return Vec::new();
        }
        let wrap_width = max_width.raw().max(1.0);
        self.layout.break_all_lines(Some(wrap_width));
        extract_shaped_lines(&self.layout, &self.text, &self.link_table)
    }
}

fn apply_text_transform(text: &str, transform: TextTransform) -> Cow<'_, str> {
    match transform {
        TextTransform::None => Cow::Borrowed(text),
        TextTransform::Uppercase => Cow::Owned(text.to_uppercase()),
        TextTransform::Lowercase => Cow::Owned(text.to_lowercase()),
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
    let mut prepared = PreparedInline::prepare(items, block_style, font_cx, layout_cx);
    prepared.break_lines(max_width)
}

fn make_text_style<'a>(
    style: &ComputedStyle,
    families: &'a [FontFamilyName<'a>],
    preserve_whitespace: bool,
    link_id: u32,
    struct_node: Option<StructNodeId>,
    link_struct_node: Option<StructNodeId>,
) -> TextStyle<'a, 'static, TextBrush> {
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
            color: style.color,
            link_id,
            struct_node,
            link_struct_node,
        },
        white_space_collapse: if preserve_whitespace {
            WhiteSpaceCollapse::Preserve
        } else {
            WhiteSpaceCollapse::Collapse
        },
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

#[allow(clippy::too_many_lines)]
fn extract_run_groups(
    run: &parley::Run<'_, TextBrush>,
    text: &str,
    link_table: &[String],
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
    let font_size = Pt(run.font_size());
    let atom_entries = merge_visual_atoms(&visual_clusters, run.is_rtl());

    let mut group_start = 0;
    while group_start < atom_entries.len() {
        let group_style = atom_entries[group_start].style_index;
        let group_color = atom_entries[group_start].color;
        let group_link_id = atom_entries[group_start].link_id;
        let group_struct_node = atom_entries[group_start].struct_node;
        let group_link_struct_node = atom_entries[group_start].link_struct_node;
        let mut group_end = group_start + 1;
        while group_end < atom_entries.len()
            && atom_entries[group_end].style_index == group_style
            && atom_entries[group_end].link_id == group_link_id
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
                runs_out.push(ShapedGlyphRun {
                    font: font_ref.clone(),
                    font_size,
                    color: group_color,
                    x_offset: Pt(run_x),
                    baseline_offset: baseline,
                    advance: Pt(group_advance),
                    text: run_text,
                    glyphs: shaped_glyphs,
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
