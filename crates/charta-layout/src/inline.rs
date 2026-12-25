//! Inline formatting context (IFC) shaping and line-breaking via `parley` + `fontique`.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;

use charta_css::{
    Color, ComputedStyle, CounterStyle, Direction, FontStyle as CssFontStyle, Hyphens,
    LeaderPattern, NumericFigure, NumericFraction, NumericSpacing, Overflow,
    OverflowWrap as CssOverflowWrap, Pt, TextAlign, TextDecoration, TextDecorationStyle,
    TextDecorationThickness, TextIndent, TextOverflow, TextShadow, TextTransform, UnicodeBidi,
    VerticalAlign, Visibility, WhiteSpace, WordBreak as CssWordBreak,
};
use parley::setting::{FontFeature, FontVariation, Tag};
use parley::style::{FontFeatures, FontVariations};
use parley::{
    Alignment, AlignmentOptions, BaseDirection, FontContext as ParleyFontContext, FontFamily,
    FontFamilyName, FontStyle as ParleyFontStyle, FontWeight, GenericFamily, IndentOptions,
    Language, Layout, LayoutContext, LineHeight, OverflowWrap as ParleyOverflowWrap, TextStyle,
    TextWrapMode, WhiteSpaceCollapse, WordBreak as ParleyWordBreak,
};

use crate::book::{FootnoteItem, eval_footnote_pseudo_text};
use crate::floats::FloatSpace;
use crate::hyphenation::{HyphensMode, SOFT_HYPHEN, split_at_best_hyphen, strip_soft_hyphens};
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

fn apply_cmyk_alpha_scale(
    cmyk: Option<charta_css::CmykColor>,
    scale: f32,
) -> Option<charta_css::CmykColor> {
    if scale >= 1.0 {
        return cmyk;
    }
    let clamped = scale.clamp(0.0, 1.0);
    cmyk.map(|c| charta_css::CmykColor::with_alpha(c.c, c.m, c.y, c.k, c.a * clamped))
}

fn cmyk_to_bits(cmyk: Option<charta_css::CmykColor>) -> Option<[u32; 5]> {
    let norm = |v: f32| {
        if v == 0.0 {
            0.0_f32.to_bits()
        } else {
            v.to_bits()
        }
    };
    cmyk.map(|c| [norm(c.c), norm(c.m), norm(c.y), norm(c.k), norm(c.a)])
}

fn bits_to_cmyk(bits: Option<[u32; 5]>) -> Option<charta_css::CmykColor> {
    bits.map(|b| charta_css::CmykColor {
        c: f32::from_bits(b[0]),
        m: f32::from_bits(b[1]),
        y: f32::from_bits(b[2]),
        k: f32::from_bits(b[3]),
        a: f32::from_bits(b[4]),
    })
}

/// Brush payload attached to `parley` style spans.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TextBrush {
    pub color: Color,
    /// Normalized IEEE-754 bit patterns `[c, m, y, k, a]` when authored via `device-cmyk(...)`.
    pub cmyk_color: Option<[u32; 5]>,
    /// `0` = no link; `n >= 1` indexes `link_table[n - 1]`.
    pub link_id: u32,
    /// `0` = no decorations; `n >= 1` indexes `decorations_table[n - 1]`.
    pub decorations_id: u32,
    /// `0` = no text-shadow; `n >= 1` indexes `text_shadows_table[n - 1]`.
    pub text_shadows_id: u32,
    /// Whether this span is visually painted (`false` for `visibility: hidden`).
    pub visible: bool,
    /// Inline vertical alignment (`super` / `sub` baseline shift).
    pub vertical_align: VerticalAlign,
    /// `0` = normal text; `n >= 1` indexes `footnotes_table[n - 1]`.
    pub footnote_id: u32,
    pub struct_node: Option<StructNodeId>,
    pub link_struct_node: Option<StructNodeId>,
}

impl Default for TextBrush {
    fn default() -> Self {
        Self {
            color: Color::BLACK,
            cmyk_color: None,
            link_id: 0,
            decorations_id: 0,
            text_shadows_id: 0,
            visible: true,
            vertical_align: VerticalAlign::Baseline,
            footnote_id: 0,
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
    /// A deferred CSS GCPM `target-counter()` reference resolved in Phase 2.
    TargetCounter {
        target_anchor: String,
        counter: String,
        counter_style: CounterStyle,
        style: ComputedStyle,
        decorations: ActiveDecorations,
        inline_opacity: f32,
        link_href: Option<String>,
        struct_node: Option<StructNodeId>,
        link_struct_node: Option<StructNodeId>,
    },
    /// A deferred CSS GCPM `leader(<pattern>)` expanded in Phase 2.
    Leader {
        pattern: LeaderPattern,
        style: ComputedStyle,
        decorations: ActiveDecorations,
        inline_opacity: f32,
        link_href: Option<String>,
        struct_node: Option<StructNodeId>,
        link_struct_node: Option<StructNodeId>,
    },
    /// A CSS GCPM `float: footnote` inline call marker + deferred footnote body.
    FootnoteCall(Box<FootnoteItem>),
    /// A synthesized inline list marker (`list-style-position: inside`) with an ASCII fallback
    /// used when the resolved font lacks coverage for the primary Unicode bullet glyph.
    ListMarker {
        text: &'static str,
        fallback: &'static str,
        style: ComputedStyle,
        struct_node: Option<StructNodeId>,
    },
}

/// Cached shaped glyph sequence for an inserted hyphen (`-`) or ellipsis (`…` / `...`).
#[derive(Debug, Clone)]
struct SpecialGlyph {
    text: &'static str,
    font: FontRef,
    font_size: Pt,
    advance: f32,
    glyphs: Vec<ShapedGlyph>,
}

/// A shaped (pre-line-break) inline formatting context that can report its
/// intrinsic `(min_content, max_content)` widths and then break lines at a
/// resolved width without repeating OpenType shaping.
pub(crate) struct PreparedInline {
    layout: Layout<TextBrush>,
    text: String,
    link_table: Vec<String>,
    decorations_table: Vec<ActiveDecorations>,
    text_shadows_table: Vec<Vec<TextShadow>>,
    footnotes_table: Vec<FootnoteItem>,
    text_indent: TextIndent,
    block_hyphens: Hyphens,
    block_lang: Option<Arc<str>>,
    block_text_align: TextAlign,
    block_text_overflow: TextOverflow,
    block_overflow_clips: bool,
    block_wraps: bool,
    block_font_size: Pt,
    /// Byte offsets inside the soft-hyphen-stripped `self.text` where `\u{00AD}` occurred.
    soft_hyphen_positions: Vec<usize>,
    hyphen_glyph: Option<SpecialGlyph>,
    ellipsis_glyph: Option<SpecialGlyph>,
    empty: bool,
}

/// A shaped line paired with any `float: footnote` items referenced on that line.
#[derive(Debug, Clone)]
pub(crate) struct ShapedLineEntry {
    pub line: ShapedLine,
    pub footnotes: Vec<FootnoteItem>,
}

/// A shaped line broken around active page floats with its resolved horizontal band.
#[derive(Debug, Clone)]
pub(crate) struct FloatWrappedLine {
    pub line: ShapedLine,
    pub footnotes: Vec<FootnoteItem>,
    pub band_x: Pt,
    pub band_w: Pt,
    pub extra_y_drop: f32,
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
        let block_overflow_clips =
            matches!(block_style.overflow_x, Overflow::Hidden | Overflow::Clip);
        let block_wraps = block_style.white_space.wraps();

        if items.is_empty() {
            return Self {
                layout: Layout::new(),
                text: String::new(),
                link_table: Vec::new(),
                decorations_table: Vec::new(),
                text_shadows_table: Vec::new(),
                footnotes_table: Vec::new(),
                text_indent,
                block_hyphens: block_style.hyphens,
                block_lang: block_style.lang.clone(),
                block_text_align: block_style.text_align,
                block_text_overflow: block_style.text_overflow,
                block_overflow_clips,
                block_wraps,
                block_font_size: block_style.font_size,
                soft_hyphen_positions: Vec::new(),
                hyphen_glyph: None,
                ellipsis_glyph: None,
                empty: true,
            };
        }

        let base_dir = if block_style.dir_auto || block_style.unicode_bidi == UnicodeBidi::Plaintext
        {
            BaseDirection::Auto
        } else if block_style.direction == Direction::Rtl {
            BaseDirection::Rtl
        } else {
            BaseDirection::Ltr
        };

        let mut link_table: Vec<String> = Vec::new();
        let mut decorations_table: Vec<ActiveDecorations> = Vec::new();
        let mut text_shadows_table: Vec<Vec<TextShadow>> = Vec::new();
        let mut footnotes_table: Vec<FootnoteItem> = Vec::new();
        let mut soft_hyphen_positions: Vec<usize> = Vec::new();

        // Fast path for single-text-item blocks (the overwhelming majority of table cells,
        // paragraphs, and headings) whose font/strut metrics match the enclosing block style:
        // resolve the text style once as the root style instead of twice (root + child span).
        let (mut layout, text, any_preserved, raw_text_for_shy) = if let [
            InlineItem::Text {
                text,
                style,
                preserve_whitespace,
                decorations,
                inline_opacity,
                link_href,
                struct_node,
                link_struct_node,
            },
        ] = items
            && style.font_size.raw().to_bits() == block_style.font_size.raw().to_bits()
            && style.line_height.to_bits() == block_style.line_height.to_bits()
            && style.font_weight == block_style.font_weight
            && style.font_style == block_style.font_style
            && style.font_family == block_style.font_family
        {
            let any_preserved = *preserve_whitespace || style.white_space.preserves_spaces();
            if text.is_empty() {
                (Layout::new(), String::new(), any_preserved, None)
            } else {
                let transformed = apply_text_transform(text, style.text_transform);
                let bidi_wrapped = apply_inline_bidi_controls(&transformed, style, block_style);
                let has_shy = style.hyphens != Hyphens::None && bidi_wrapped.contains(SOFT_HYPHEN);
                let clean_text = if bidi_wrapped.contains(SOFT_HYPHEN) {
                    let mut stripped = String::with_capacity(bidi_wrapped.len());
                    for ch in bidi_wrapped.chars() {
                        if ch == SOFT_HYPHEN {
                            if has_shy {
                                soft_hyphen_positions.push(stripped.len());
                            }
                        } else {
                            stripped.push(ch);
                        }
                    }
                    Cow::Owned(stripped)
                } else {
                    bidi_wrapped
                };
                if clean_text.is_empty() {
                    (Layout::new(), String::new(), any_preserved, None)
                } else {
                    let link_id = if let Some(href) = link_href {
                        link_table.push(href.clone());
                        1
                    } else {
                        0
                    };
                    let decorations_id = if decorations.is_empty() {
                        0
                    } else {
                        decorations_table.push(*decorations);
                        1
                    };
                    let text_shadows_id = if style.text_shadows.is_empty() {
                        0
                    } else {
                        text_shadows_table.push(style.text_shadows.clone());
                        1
                    };
                    let families = to_parley_families(&style.font_family);
                    let features = build_font_features(style);
                    let variations = build_font_variations(style);
                    let root_text_style = make_text_style(
                        style,
                        &families,
                        &features,
                        &variations,
                        *preserve_whitespace,
                        link_id,
                        decorations_id,
                        text_shadows_id,
                        0,
                        *inline_opacity,
                        *struct_node,
                        *link_struct_node,
                    );
                    let mut builder = layout_cx.tree_builder(font_cx, 1.0, false, &root_text_style);
                    builder.set_base_direction(base_dir);
                    builder.push_text(&clean_text);
                    let (layout, built_text) = builder.build();
                    let raw = has_shy.then(|| clean_text.into_owned());
                    (layout, built_text, any_preserved, raw)
                }
            }
        } else {
            let mut resolved_markers: Vec<&'static str> = Vec::new();
            for item in items {
                if let InlineItem::ListMarker {
                    text,
                    fallback,
                    style,
                    ..
                } = item
                {
                    let probe = text.trim_end();
                    let chosen = if font_covers_text(style, probe, font_cx, layout_cx) {
                        *text
                    } else {
                        *fallback
                    };
                    resolved_markers.push(chosen);
                }
            }
            let mut marker_idx = 0usize;

            let root_families = to_parley_families(&block_style.font_family);
            let root_features = build_font_features(block_style);
            let root_variations = build_font_variations(block_style);
            let root_text_style = make_text_style(
                block_style,
                &root_families,
                &root_features,
                &root_variations,
                false,
                0,
                0,
                0,
                0,
                1.0,
                None,
                None,
            );

            // `scale = 1.0`, `quantize = false`: PDF output is vector-space points, not pixel-snapped.
            let mut builder = layout_cx.tree_builder(font_cx, 1.0, false, &root_text_style);
            builder.set_base_direction(base_dir);
            let has_shy_items = items.iter().any(|item| match item {
                InlineItem::Text { text, style, .. } => {
                    style.hyphens != Hyphens::None && text.contains(SOFT_HYPHEN)
                }
                _ => false,
            });
            let mut raw_text_for_shy = has_shy_items.then(String::new);
            let mut any_preserved = false;

            let mut push_link = |href_opt: &Option<String>| -> u32 {
                if let Some(href) = href_opt {
                    if let Some(pos) = link_table.iter().position(|h| h == href) {
                        u32::try_from(pos + 1).unwrap_or(0)
                    } else {
                        link_table.push(href.clone());
                        u32::try_from(link_table.len()).unwrap_or(0)
                    }
                } else {
                    0
                }
            };
            let mut push_dec = |decorations: &ActiveDecorations| -> u32 {
                if decorations.is_empty() {
                    0
                } else if let Some(pos) = decorations_table.iter().position(|d| d == decorations) {
                    u32::try_from(pos + 1).unwrap_or(0)
                } else {
                    decorations_table.push(*decorations);
                    u32::try_from(decorations_table.len()).unwrap_or(0)
                }
            };
            let mut push_shadows = |shadows: &[TextShadow]| -> u32 {
                if shadows.is_empty() {
                    0
                } else if let Some(pos) = text_shadows_table
                    .iter()
                    .position(|s| s.as_slice() == shadows)
                {
                    u32::try_from(pos + 1).unwrap_or(0)
                } else {
                    text_shadows_table.push(shadows.to_vec());
                    u32::try_from(text_shadows_table.len()).unwrap_or(0)
                }
            };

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
                        let link_id = push_link(link_href);
                        let decorations_id = push_dec(decorations);
                        let text_shadows_id = push_shadows(&style.text_shadows);
                        let families = to_parley_families(&style.font_family);
                        let features = build_font_features(style);
                        let variations = build_font_variations(style);
                        let span_style = make_text_style(
                            style,
                            &families,
                            &features,
                            &variations,
                            *preserve_whitespace,
                            link_id,
                            decorations_id,
                            text_shadows_id,
                            0,
                            *inline_opacity,
                            *struct_node,
                            *link_struct_node,
                        );
                        let transformed = apply_text_transform(text, style.text_transform);
                        let bidi_wrapped =
                            apply_inline_bidi_controls(&transformed, style, block_style);
                        let raw_base = raw_text_for_shy.as_ref().map_or(0, String::len);
                        let clean_text = if bidi_wrapped.contains(SOFT_HYPHEN) {
                            let record_shy = style.hyphens != Hyphens::None;
                            let mut stripped = String::with_capacity(bidi_wrapped.len());
                            for ch in bidi_wrapped.chars() {
                                if ch == SOFT_HYPHEN {
                                    if record_shy {
                                        soft_hyphen_positions.push(raw_base + stripped.len());
                                    }
                                } else {
                                    stripped.push(ch);
                                }
                            }
                            Cow::Owned(stripped)
                        } else {
                            bidi_wrapped
                        };
                        if clean_text.is_empty() {
                            continue;
                        }
                        if let Some(ref mut raw) = raw_text_for_shy {
                            raw.push_str(&clean_text);
                        }
                        builder.push_style_span(span_style);
                        builder.push_text(&clean_text);
                        builder.pop_style_span();
                    }
                    InlineItem::LineBreak { style } => {
                        let families = to_parley_families(&style.font_family);
                        let features = build_font_features(style);
                        let variations = build_font_variations(style);
                        let mut span_style = make_text_style(
                            style,
                            &families,
                            &features,
                            &variations,
                            false,
                            0,
                            0,
                            0,
                            0,
                            1.0,
                            None,
                            None,
                        );
                        span_style.white_space_collapse = WhiteSpaceCollapse::PreserveBreaks;
                        if let Some(ref mut raw) = raw_text_for_shy {
                            raw.push('\n');
                        }
                        builder.push_style_span(span_style);
                        builder.push_text("\n");
                        builder.pop_style_span();
                    }
                    InlineItem::TargetCounter {
                        style,
                        decorations,
                        inline_opacity,
                        link_href,
                        struct_node,
                        link_struct_node,
                        ..
                    } => {
                        any_preserved = true;
                        let link_id = push_link(link_href);
                        let decorations_id = push_dec(decorations);
                        let text_shadows_id = push_shadows(&style.text_shadows);
                        let families = to_parley_families(&style.font_family);
                        let features = build_font_features(style);
                        let variations = build_font_variations(style);
                        let span_style = make_text_style(
                            style,
                            &families,
                            &features,
                            &variations,
                            true,
                            link_id,
                            decorations_id,
                            text_shadows_id,
                            0,
                            *inline_opacity,
                            *struct_node,
                            *link_struct_node,
                        );
                        if let Some(ref mut raw) = raw_text_for_shy {
                            raw.push_str("00");
                        }
                        builder.push_style_span(span_style);
                        builder.push_text("00");
                        builder.pop_style_span();
                    }
                    InlineItem::Leader {
                        style,
                        decorations,
                        inline_opacity,
                        link_href,
                        struct_node,
                        link_struct_node,
                        ..
                    } => {
                        any_preserved = true;
                        let link_id = push_link(link_href);
                        let decorations_id = push_dec(decorations);
                        let text_shadows_id = push_shadows(&style.text_shadows);
                        let families = to_parley_families(&style.font_family);
                        let features = build_font_features(style);
                        let variations = build_font_variations(style);
                        let span_style = make_text_style(
                            style,
                            &families,
                            &features,
                            &variations,
                            true,
                            link_id,
                            decorations_id,
                            text_shadows_id,
                            0,
                            *inline_opacity,
                            *struct_node,
                            *link_struct_node,
                        );
                        if let Some(ref mut raw) = raw_text_for_shy {
                            raw.push(' ');
                        }
                        builder.push_style_span(span_style);
                        builder.push_text(" ");
                        builder.pop_style_span();
                    }
                    InlineItem::FootnoteCall(fn_item) => {
                        any_preserved = true;
                        footnotes_table.push((**fn_item).clone());
                        let fn_id = u32::try_from(footnotes_table.len()).unwrap_or(0);
                        let call_text =
                            eval_footnote_pseudo_text(&fn_item.call_style.content, fn_item.ordinal);
                        let text_shadows_id = push_shadows(&fn_item.call_style.text_shadows);
                        let families = to_parley_families(&fn_item.call_style.font_family);
                        let features = build_font_features(&fn_item.call_style);
                        let variations = build_font_variations(&fn_item.call_style);
                        let span_style = make_text_style(
                            &fn_item.call_style,
                            &families,
                            &features,
                            &variations,
                            true,
                            0,
                            0,
                            text_shadows_id,
                            fn_id,
                            fn_item.call_style.opacity,
                            fn_item.struct_node,
                            None,
                        );
                        builder.push_style_span(span_style);
                        // Always emit at least a zero-width placeholder so the cluster carries `fn_id`.
                        let pushed = if call_text.is_empty() {
                            "\u{200B}"
                        } else {
                            call_text.as_str()
                        };
                        if let Some(ref mut raw) = raw_text_for_shy {
                            raw.push_str(pushed);
                        }
                        builder.push_text(pushed);
                        builder.pop_style_span();
                    }
                    InlineItem::ListMarker {
                        fallback,
                        style,
                        struct_node,
                        ..
                    } => {
                        any_preserved = true;
                        let chosen = resolved_markers
                            .get(marker_idx)
                            .copied()
                            .unwrap_or(*fallback);
                        marker_idx += 1;
                        let text_shadows_id = push_shadows(&style.text_shadows);
                        let families = to_parley_families(&style.font_family);
                        let features = build_font_features(style);
                        let variations = build_font_variations(style);
                        let span_style = make_text_style(
                            style,
                            &families,
                            &features,
                            &variations,
                            true,
                            0,
                            0,
                            text_shadows_id,
                            0,
                            1.0,
                            *struct_node,
                            None,
                        );
                        builder.push_style_span(span_style);
                        if let Some(ref mut raw) = raw_text_for_shy {
                            raw.push_str(chosen);
                        }
                        builder.push_text(chosen);
                        builder.pop_style_span();
                    }
                }
            }

            let (layout, text) = builder.build();
            (layout, text, any_preserved, raw_text_for_shy)
        };
        let soft_hyphen_positions = if let Some(raw) = raw_text_for_shy {
            remap_soft_hyphen_offsets(&raw, &text, &soft_hyphen_positions)
        } else {
            soft_hyphen_positions
        };
        if text.is_empty() || (!any_preserved && text.trim().is_empty() && !text.contains('\n')) {
            return Self {
                layout,
                text,
                link_table,
                decorations_table,
                text_shadows_table,
                footnotes_table,
                text_indent,
                block_hyphens: block_style.hyphens,
                block_lang: block_style.lang.clone(),
                block_text_align: block_style.text_align,
                block_text_overflow: block_style.text_overflow,
                block_overflow_clips,
                block_wraps,
                block_font_size: block_style.font_size,
                soft_hyphen_positions,
                hyphen_glyph: None,
                ellipsis_glyph: None,
                empty: true,
            };
        }

        let alignment = match block_style.text_align {
            TextAlign::Start => Alignment::Start,
            TextAlign::End => Alignment::End,
            TextAlign::Left => Alignment::Left,
            TextAlign::Right => Alignment::Right,
            TextAlign::Center => Alignment::Center,
            TextAlign::Justify => Alignment::Justify,
        };
        layout.set_alignment(alignment, AlignmentOptions::default());

        let needs_hyphen =
            block_style.hyphens == Hyphens::Auto || !soft_hyphen_positions.is_empty();
        let hyphen_glyph = if needs_hyphen {
            resolve_special_glyph(block_style, "-", font_cx, layout_cx)
        } else {
            None
        };

        let needs_ellipsis =
            block_style.text_overflow == TextOverflow::Ellipsis && block_overflow_clips;
        let ellipsis_glyph = if needs_ellipsis {
            resolve_ellipsis_glyph(block_style, font_cx, layout_cx)
        } else {
            None
        };

        Self {
            layout,
            text,
            link_table,
            decorations_table,
            text_shadows_table,
            footnotes_table,
            text_indent,
            block_hyphens: block_style.hyphens,
            block_lang: block_style.lang.clone(),
            block_text_align: block_style.text_align,
            block_text_overflow: block_style.text_overflow,
            block_overflow_clips,
            block_wraps,
            block_font_size: block_style.font_size,
            soft_hyphen_positions,
            hyphen_glyph,
            ellipsis_glyph,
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
        self.break_lines_with_footnotes(max_width)
            .into_iter()
            .map(|e| e.line)
            .collect()
    }

    /// Breaks and aligns the already-shaped text within `max_width`, preserving per-line footnote calls.
    pub(crate) fn break_lines_with_footnotes(&mut self, max_width: Pt) -> Vec<ShapedLineEntry> {
        if self.empty {
            return Vec::new();
        }
        let wrap_width = max_width.raw().max(1.0);
        let indent = self.text_indent.resolve(Pt(wrap_width)).raw();
        self.layout
            .set_text_indent(indent, IndentOptions::default());
        self.layout.break_all_lines(Some(wrap_width));
        let mut entries = extract_shaped_lines_with_footnotes(
            &self.layout,
            &self.text,
            &self.link_table,
            &self.decorations_table,
            &self.text_shadows_table,
            &self.footnotes_table,
        );

        let ellipsis_active = self.block_text_overflow == TextOverflow::Ellipsis
            && self.block_overflow_clips
            && self.ellipsis_glyph.is_some();
        let hyphens_enabled =
            self.block_hyphens == Hyphens::Auto || !self.soft_hyphen_positions.is_empty();
        let suppress_hyphens = ellipsis_active && !self.block_wraps;

        if hyphens_enabled && !suppress_hyphens {
            if let Some(hyphen_glyph) = &self.hyphen_glyph {
                let mode = match self.block_hyphens {
                    Hyphens::None => HyphensMode::None,
                    Hyphens::Manual => HyphensMode::Manual,
                    Hyphens::Auto => HyphensMode::Auto,
                };
                entries = apply_hyphenation_to_lines(
                    entries,
                    wrap_width,
                    indent,
                    self.block_lang.as_deref(),
                    mode,
                    self.block_text_align,
                    self.block_font_size,
                    &self.soft_hyphen_positions,
                    &self.text,
                    hyphen_glyph,
                );
            }
        }

        if ellipsis_active {
            if let Some(ellipsis_glyph) = &self.ellipsis_glyph {
                apply_ellipsis_to_lines(&mut entries, wrap_width, ellipsis_glyph);
            }
        }

        entries
    }

    /// Breaks lines progressively against variable-width horizontal bands carved out by active floats.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn break_lines_around_floats(
        &mut self,
        content_x: Pt,
        content_width: Pt,
        start_y: f32,
        page_content_h: f32,
        floats: &FloatSpace,
        block_style: &ComputedStyle,
    ) -> Vec<FloatWrappedLine> {
        if self.empty {
            return Vec::new();
        }
        let full_w = content_width.raw().max(1.0);
        let indent = self.text_indent.resolve(Pt(full_w)).raw();
        self.layout
            .set_text_indent(indent, IndentOptions::default());
        // Keep left-aligned inside parley so we can apply per-line alignment within each line's own band.
        self.layout
            .set_alignment(Alignment::Left, AlignmentOptions::default());

        let est_line_h = (block_style.font_size.raw() * block_style.line_height).max(1.0);
        let min_usable_w = (block_style.font_size.raw() * 1.5).max(12.0).min(full_w);

        let mut y = start_y;
        let mut line_meta: Vec<(f32, f32, f32)> = Vec::new();
        let mut breaker = self.layout.break_lines();
        breaker.state_mut().set_layout_max_advance(full_w);

        loop {
            let (band_x, band_w, drop_y) =
                if y < page_content_h - 0.05 && floats.has_active_below(y) {
                    let mut extra_drop = 0.0_f32;
                    loop {
                        let (bx, bw) =
                            floats.available_band(y, y + est_line_h, content_x.raw(), full_w);
                        if bw >= min_usable_w || (bw - full_w).abs() < 0.05 {
                            break (bx, bw.max(1.0), extra_drop);
                        }
                        if let Some(next_y) = floats.next_drop_y(y) {
                            extra_drop += next_y - y;
                            y = next_y;
                        } else {
                            break (content_x.raw(), full_w, extra_drop);
                        }
                    }
                } else {
                    (content_x.raw(), full_w, 0.0)
                };

            breaker.state_mut().set_line_max_advance(band_w);
            match breaker.break_next() {
                Some(parley::YieldData::LineBreak(data)) => {
                    let line_h = data.metrics.line_height.max(0.0);
                    line_meta.push((band_x, band_w, drop_y));
                    y += line_h;
                }
                Some(_) => {}
                None => break,
            }
        }
        breaker.finish();

        let lines = extract_shaped_lines_with_footnotes(
            &self.layout,
            &self.text,
            &self.link_table,
            &self.decorations_table,
            &self.text_shadows_table,
            &self.footnotes_table,
        );

        let is_rtl = self.layout.is_rtl();
        lines
            .into_iter()
            .zip(line_meta)
            .map(|(mut entry, (band_x, band_w, extra_y_drop))| {
                let effective_align = match block_style.text_align {
                    TextAlign::Start => {
                        if is_rtl {
                            TextAlign::Right
                        } else {
                            TextAlign::Left
                        }
                    }
                    TextAlign::End => {
                        if is_rtl {
                            TextAlign::Left
                        } else {
                            TextAlign::Right
                        }
                    }
                    other => other,
                };
                let shift = match effective_align {
                    TextAlign::Right | TextAlign::Center => {
                        let max_end = entry
                            .line
                            .runs
                            .iter()
                            .map(|r| r.x_offset.raw() + r.advance.raw())
                            .fold(0.0_f32, f32::max);
                        let slack = (band_w - max_end).max(0.0);
                        if effective_align == TextAlign::Center {
                            slack * 0.5
                        } else {
                            slack
                        }
                    }
                    TextAlign::Left | TextAlign::Justify | TextAlign::Start | TextAlign::End => 0.0,
                };
                if shift > 0.0 {
                    for run in &mut entry.line.runs {
                        run.x_offset = Pt(run.x_offset.raw() + shift);
                    }
                }
                FloatWrappedLine {
                    line: entry.line,
                    footnotes: entry.footnotes,
                    band_x: Pt(band_x),
                    band_w: Pt(band_w),
                    extra_y_drop,
                }
            })
            .collect()
    }
}

fn apply_inline_bidi_controls<'a>(
    text: &'a str,
    style: &ComputedStyle,
    block_style: &ComputedStyle,
) -> Cow<'a, str> {
    let (prefix, suffix) = match style.unicode_bidi {
        UnicodeBidi::Normal => {
            if style.direction == block_style.direction {
                return Cow::Borrowed(text);
            }
            match style.direction {
                Direction::Ltr => ("\u{2066}", "\u{2069}"),
                Direction::Rtl => ("\u{2067}", "\u{2069}"),
            }
        }
        UnicodeBidi::Isolate => {
            if style.dir_auto {
                ("\u{2068}", "\u{2069}")
            } else if style.direction == block_style.direction
                && block_style.unicode_bidi == UnicodeBidi::Isolate
                && !block_style.dir_auto
            {
                // Avoid redundant isolate markers when text inherits the block's own `dir="..."`.
                return Cow::Borrowed(text);
            } else {
                match style.direction {
                    Direction::Ltr => ("\u{2066}", "\u{2069}"),
                    Direction::Rtl => ("\u{2067}", "\u{2069}"),
                }
            }
        }
        UnicodeBidi::Embed => match style.direction {
            Direction::Ltr => ("\u{202A}", "\u{202C}"),
            Direction::Rtl => ("\u{202B}", "\u{202C}"),
        },
        UnicodeBidi::BidiOverride => match style.direction {
            Direction::Ltr => ("\u{202D}", "\u{202C}"),
            Direction::Rtl => ("\u{202E}", "\u{202C}"),
        },
        UnicodeBidi::IsolateOverride => match style.direction {
            Direction::Ltr => ("\u{2066}\u{202D}", "\u{202C}\u{2069}"),
            Direction::Rtl => ("\u{2067}\u{202E}", "\u{202C}\u{2069}"),
        },
        UnicodeBidi::Plaintext => ("\u{2068}", "\u{2069}"),
    };

    let mut out = String::with_capacity(prefix.len() + text.len() + suffix.len());
    out.push_str(prefix);
    out.push_str(text);
    out.push_str(suffix);
    Cow::Owned(out)
}

fn is_bidi_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{200B}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{061C}'
    )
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

/// Shapes a sequence of [`InlineItem`]s into wrapped, aligned [`ShapedLineEntry`]s
/// (preserving per-line footnote calls) within `max_width`.
pub(crate) fn shape_inline_entries_with_indent(
    items: &[InlineItem],
    block_style: &ComputedStyle,
    apply_text_indent: bool,
    max_width: Pt,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
) -> Vec<ShapedLineEntry> {
    let mut prepared = PreparedInline::prepare_with_indent(
        items,
        block_style,
        apply_text_indent,
        font_cx,
        layout_cx,
    );
    prepared.break_lines_with_footnotes(max_width)
}

/// Shapes a sequence of [`InlineItem`]s into wrapped, aligned [`ShapedLineEntry`]s,
/// optionally applying CSS `::first-letter` and `::first-line` pseudo-element styles.
///
/// Falls through directly to [`shape_inline_entries_with_indent`] when both pseudo styles
/// are `None`, incurring zero overhead on normal blocks.
#[allow(clippy::too_many_arguments)]
pub(crate) fn shape_inline_entries_with_pseudos(
    items: &[InlineItem],
    block_style: &ComputedStyle,
    apply_text_indent: bool,
    max_width: Pt,
    first_letter_style: Option<&ComputedStyle>,
    first_line_style: Option<&ComputedStyle>,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
) -> Vec<ShapedLineEntry> {
    if first_letter_style.is_none() && first_line_style.is_none() {
        return shape_inline_entries_with_indent(
            items,
            block_style,
            apply_text_indent,
            max_width,
            font_cx,
            layout_cx,
        );
    }

    let (base_items, fl_range_bytes) = if let Some(fl_style) = first_letter_style {
        apply_first_letter_to_items(items, fl_style)
    } else {
        (items.to_vec(), None)
    };

    let Some(fline_style) = first_line_style else {
        return shape_inline_entries_with_indent(
            &base_items,
            block_style,
            apply_text_indent,
            max_width,
            font_cx,
            layout_cx,
        );
    };

    // Pass 1: find the character/byte boundary where the first wrapped line ends.
    let mut probe = PreparedInline::prepare_with_indent(
        &base_items,
        block_style,
        apply_text_indent,
        font_cx,
        layout_cx,
    );
    let probe_lines = probe.break_lines_with_footnotes(max_width);
    let Some(first_line_end_chars) = probe_lines.first().map(count_line_chars) else {
        return probe_lines;
    };
    if first_line_end_chars == 0 {
        return probe_lines;
    }

    // Pass 2: apply `::first-line` style to line 0 (skipping `::first-letter` bytes so
    // `::first-letter` retains higher specificity per CSS Pseudo-Elements Level 4).
    let styled_items = apply_first_line_to_items(
        &base_items,
        fline_style,
        first_line_end_chars,
        fl_range_bytes.as_ref(),
    );
    shape_inline_entries_with_indent(
        &styled_items,
        block_style,
        apply_text_indent,
        max_width,
        font_cx,
        layout_cx,
    )
}

/// Translates `font-variant-numeric` and explicit `font-feature-settings` into Parley
/// `FontFeature` entries, with explicit `font-feature-settings` overriding matching tags.
fn build_font_features(style: &ComputedStyle) -> Vec<FontFeature> {
    let fvn = style.font_variant_numeric;
    if fvn.is_normal() && style.font_feature_settings.is_empty() {
        return Vec::new();
    }
    let mut features = Vec::new();
    if !fvn.is_normal() {
        match fvn.spacing {
            Some(NumericSpacing::TabularNums) => {
                features.push(FontFeature::new(Tag::new(b"tnum"), 1));
            }
            Some(NumericSpacing::ProportionalNums) => {
                features.push(FontFeature::new(Tag::new(b"pnum"), 1));
            }
            None => {}
        }
        match fvn.figure {
            Some(NumericFigure::LiningNums) => {
                features.push(FontFeature::new(Tag::new(b"lnum"), 1));
            }
            Some(NumericFigure::OldstyleNums) => {
                features.push(FontFeature::new(Tag::new(b"onum"), 1));
            }
            None => {}
        }
        match fvn.fraction {
            Some(NumericFraction::DiagonalFractions) => {
                features.push(FontFeature::new(Tag::new(b"frac"), 1));
            }
            Some(NumericFraction::StackedFractions) => {
                features.push(FontFeature::new(Tag::new(b"afrc"), 1));
            }
            None => {}
        }
        if fvn.slashed_zero {
            features.push(FontFeature::new(Tag::new(b"zero"), 1));
        }
    }
    for setting in &style.font_feature_settings {
        let tag = Tag::from_bytes(setting.tag);
        let value = u16::try_from(setting.value).unwrap_or(u16::MAX);
        if let Some(existing) = features.iter_mut().find(|f| f.tag == tag) {
            existing.value = value;
        } else {
            features.push(FontFeature::new(tag, value));
        }
    }
    features
}

fn build_font_variations(style: &ComputedStyle) -> Vec<FontVariation> {
    if style.font_variation_settings.is_empty() {
        return Vec::new();
    }
    style
        .font_variation_settings
        .iter()
        .map(|v| FontVariation::new(Tag::from_bytes(v.tag), v.value))
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn make_text_style<'a, 'b>(
    style: &ComputedStyle,
    families: &'a [FontFamilyName<'a>],
    features: &'b [FontFeature],
    variations: &'b [FontVariation],
    preserve_whitespace: bool,
    link_id: u32,
    decorations_id: u32,
    text_shadows_id: u32,
    footnote_id: u32,
    inline_opacity: f32,
    struct_node: Option<StructNodeId>,
    link_struct_node: Option<StructNodeId>,
) -> TextStyle<'a, 'b, TextBrush> {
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

    let locale = style.lang.as_deref().and_then(|l| Language::parse(l).ok());

    let color = apply_alpha_scale(style.color, inline_opacity);

    let font_features = if features.is_empty() {
        FontFeatures::empty()
    } else {
        FontFeatures::List(Cow::Borrowed(features))
    };

    let font_variations = if variations.is_empty() {
        FontVariations::empty()
    } else {
        FontVariations::List(Cow::Borrowed(variations))
    };

    TextStyle {
        font_family: FontFamily::List(Cow::Borrowed(families)),
        font_size: style.font_size.raw().max(0.1),
        font_weight: FontWeight::new(f32::from(style.font_weight)),
        font_style: match style.font_style {
            CssFontStyle::Normal => ParleyFontStyle::Normal,
            CssFontStyle::Italic => ParleyFontStyle::Italic,
            CssFontStyle::Oblique => ParleyFontStyle::Oblique(None),
        },
        font_features,
        font_variations,
        line_height: LineHeight::FontSizeRelative(style.line_height.max(0.5)),
        letter_spacing: style.letter_spacing.raw(),
        word_spacing: style.word_spacing.raw(),
        locale,
        brush: TextBrush {
            color,
            cmyk_color: cmyk_to_bits(apply_cmyk_alpha_scale(style.cmyk_color, inline_opacity)),
            link_id,
            decorations_id,
            text_shadows_id,
            visible: style.visibility == Visibility::Visible,
            vertical_align: style.vertical_align,
            footnote_id,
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
    cmyk_color: Option<[u32; 5]>,
    link_id: u32,
    decorations_id: u32,
    text_shadows_id: u32,
    visible: bool,
    vertical_align: VerticalAlign,
    struct_node: Option<StructNodeId>,
    link_struct_node: Option<StructNodeId>,
    text_range: Range<usize>,
    glyphs: Vec<parley::Glyph>,
    advance: f32,
}

/// Converts a laid-out `parley::Layout` into independent [`ShapedLineEntry`]s carrying
/// zero-copy font references, cluster-accurate UTF-8 text ranges, and per-line footnote calls.
fn extract_shaped_lines_with_footnotes(
    layout: &Layout<TextBrush>,
    text: &str,
    link_table: &[String],
    decorations_table: &[ActiveDecorations],
    text_shadows_table: &[Vec<TextShadow>],
    footnotes_table: &[FootnoteItem],
) -> Vec<ShapedLineEntry> {
    let mut shaped_lines = Vec::with_capacity(layout.len());

    for line in layout.lines() {
        let metrics = line.metrics();
        let line_top = metrics.block_min_coord;
        let line_height = Pt(metrics.line_height.max(0.0));
        let baseline = Pt((metrics.baseline - line_top).max(0.0));

        let mut runs_out = Vec::new();
        let mut cursor_x = metrics.inline_min_coord + metrics.offset;
        let mut seen_fn_ids: Vec<u32> = Vec::new();

        for run in line.runs() {
            if !footnotes_table.is_empty() {
                for cluster in run.visual_clusters() {
                    let fid = cluster.style().brush.footnote_id;
                    if fid > 0 && !seen_fn_ids.contains(&fid) {
                        seen_fn_ids.push(fid);
                    }
                }
            }
            extract_run_groups(
                &run,
                text,
                link_table,
                decorations_table,
                text_shadows_table,
                baseline,
                &mut cursor_x,
                &mut runs_out,
            );
        }

        let footnotes = seen_fn_ids
            .into_iter()
            .filter_map(|fid| footnotes_table.get((fid - 1) as usize).cloned())
            .collect();

        shaped_lines.push(ShapedLineEntry {
            line: ShapedLine {
                height: line_height,
                baseline,
                runs: runs_out,
            },
            footnotes,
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

#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
fn extract_run_groups(
    run: &parley::Run<'_, TextBrush>,
    text: &str,
    link_table: &[String],
    decorations_table: &[ActiveDecorations],
    text_shadows_table: &[Vec<TextShadow>],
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
        let group_cmyk = atom_entries[group_start].cmyk_color;
        let group_link_id = atom_entries[group_start].link_id;
        let group_dec_id = atom_entries[group_start].decorations_id;
        let group_shadows_id = atom_entries[group_start].text_shadows_id;
        let group_visible = atom_entries[group_start].visible;
        let group_valign = atom_entries[group_start].vertical_align;
        let group_struct_node = atom_entries[group_start].struct_node;
        let group_link_struct_node = atom_entries[group_start].link_struct_node;
        let mut group_end = group_start + 1;
        while group_end < atom_entries.len()
            && atom_entries[group_end].style_index == group_style
            && atom_entries[group_end].cmyk_color == group_cmyk
            && atom_entries[group_end].link_id == group_link_id
            && atom_entries[group_end].decorations_id == group_dec_id
            && atom_entries[group_end].text_shadows_id == group_shadows_id
            && atom_entries[group_end].visible == group_visible
            && atom_entries[group_end].vertical_align == group_valign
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
                let cluster_text = &run_text[local_start..local_end];
                let only_bidi_controls =
                    !cluster_text.is_empty() && cluster_text.chars().all(is_bidi_format_char);

                for g in &entry.glyphs {
                    if g.id == 0 && only_bidi_controls {
                        continue;
                    }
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
                let text_shadows = if group_shadows_id > 0 {
                    text_shadows_table
                        .get((group_shadows_id - 1) as usize)
                        .cloned()
                        .unwrap_or_default()
                } else {
                    Vec::new()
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
                let effective_baseline = match group_valign {
                    VerticalAlign::Super => Pt(baseline.raw() - 0.40 * font_size_f32),
                    VerticalAlign::Sub => Pt(baseline.raw() + 0.25 * font_size_f32),
                    _ => baseline,
                };
                runs_out.push(ShapedGlyphRun {
                    font: font_ref.clone(),
                    font_size,
                    color: group_color,
                    x_offset: Pt(run_x),
                    baseline_offset: effective_baseline,
                    advance: Pt(group_advance),
                    text: run_text,
                    glyphs: shaped_glyphs,
                    decorations,
                    visible: group_visible,
                    cmyk_color: bits_to_cmyk(group_cmyk),
                    text_shadows,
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
        let cmyk_color = brush.cmyk_color;
        let link_id = brush.link_id;
        let decorations_id = brush.decorations_id;
        let text_shadows_id = brush.text_shadows_id;
        let visible = brush.visible;
        let vertical_align = brush.vertical_align;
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
            cmyk_color,
            link_id,
            decorations_id,
            text_shadows_id,
            visible,
            vertical_align,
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

// ---------------------------------------------------------------------------
// Special glyph resolution (`-`, `…` / `...`)
// ---------------------------------------------------------------------------

/// Returns `true` when `sample` shapes under `style` with at least one glyph and
/// zero `.notdef` (`glyph_id == 0`) glyphs across all runs.
pub(crate) fn font_covers_text(
    style: &ComputedStyle,
    sample: &str,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
) -> bool {
    if sample.is_empty() {
        return true;
    }
    let families = to_parley_families(&style.font_family);
    let features = build_font_features(style);
    let variations = build_font_variations(style);
    let ts = make_text_style(
        style,
        &families,
        &features,
        &variations,
        true,
        0,
        0,
        0,
        0,
        1.0,
        None,
        None,
    );
    let mut builder = layout_cx.tree_builder(font_cx, 1.0, false, &ts);
    builder.push_text(sample);
    let (mut layout, text) = builder.build();
    layout.break_all_lines(None);
    let entries = extract_shaped_lines_with_footnotes(&layout, &text, &[], &[], &[], &[]);
    let Some(first) = entries.first() else {
        return false;
    };
    !first.line.runs.is_empty()
        && first
            .line
            .runs
            .iter()
            .all(|r| !r.glyphs.is_empty() && r.glyphs.iter().all(|g| g.glyph_id != 0))
}

fn resolve_special_glyph(
    style: &ComputedStyle,
    sample: &'static str,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
) -> Option<SpecialGlyph> {
    let families = to_parley_families(&style.font_family);
    let features = build_font_features(style);
    let variations = build_font_variations(style);
    let ts = make_text_style(
        style,
        &families,
        &features,
        &variations,
        true,
        0,
        0,
        0,
        0,
        1.0,
        None,
        None,
    );
    let mut builder = layout_cx.tree_builder(font_cx, 1.0, false, &ts);
    builder.push_text(sample);
    let (mut layout, text) = builder.build();
    layout.break_all_lines(None);
    let entries = extract_shaped_lines_with_footnotes(&layout, &text, &[], &[], &[], &[]);
    let run = entries.first()?.line.runs.first()?;
    if run.glyphs.is_empty() || run.glyphs.iter().any(|g| g.glyph_id == 0) {
        return None;
    }
    Some(SpecialGlyph {
        text: sample,
        font: run.font.clone(),
        font_size: run.font_size,
        advance: run.advance.raw(),
        glyphs: run.glyphs.clone(),
    })
}

fn resolve_ellipsis_glyph(
    style: &ComputedStyle,
    font_cx: &mut ParleyFontContext,
    layout_cx: &mut LayoutContext<TextBrush>,
) -> Option<SpecialGlyph> {
    resolve_special_glyph(style, "\u{2026}", font_cx, layout_cx)
        .or_else(|| resolve_special_glyph(style, "...", font_cx, layout_cx))
}

fn make_run_from_special(
    special: &SpecialGlyph,
    x_offset: f32,
    template: Option<&ShapedGlyphRun>,
    fallback_baseline: Pt,
) -> ShapedGlyphRun {
    let (
        color,
        cmyk_color,
        text_shadows,
        baseline_offset,
        decorations,
        visible,
        link_href,
        struct_node,
        link_struct_node,
    ) = if let Some(t) = template {
        (
            t.color,
            t.cmyk_color,
            t.text_shadows.clone(),
            t.baseline_offset,
            t.decorations,
            t.visible,
            t.link_href.clone(),
            t.struct_node,
            t.link_struct_node,
        )
    } else {
        (
            Color::BLACK,
            None,
            Vec::new(),
            fallback_baseline,
            RunDecorations::default(),
            true,
            None,
            None,
            None,
        )
    };
    ShapedGlyphRun {
        font: special.font.clone(),
        font_size: special.font_size,
        color,
        x_offset: Pt(x_offset),
        baseline_offset,
        advance: Pt(special.advance),
        text: special.text.to_owned(),
        glyphs: special.glyphs.clone(),
        decorations,
        visible,
        cmyk_color,
        text_shadows,
        link_href,
        struct_node,
        link_struct_node,
    }
}

// ---------------------------------------------------------------------------
// Hyphenation post-pass
// ---------------------------------------------------------------------------

fn reconstruct_with_soft_hyphens(
    word: &str,
    word_abs_start: usize,
    shy_positions: &[usize],
) -> String {
    let word_abs_end = word_abs_start + word.len();
    let relevant: Vec<usize> = shy_positions
        .iter()
        .copied()
        .filter(|&p| p > word_abs_start && p < word_abs_end)
        .collect();
    if relevant.is_empty() {
        return word.to_owned();
    }
    let mut out = String::with_capacity(word.len() + relevant.len() * SOFT_HYPHEN.len_utf8());
    let mut prev = 0usize;
    for abs_pos in relevant {
        let rel = abs_pos - word_abs_start;
        if rel <= word.len() && word.is_char_boundary(rel) && rel >= prev {
            out.push_str(&word[prev..rel]);
            out.push(SOFT_HYPHEN);
            prev = rel;
        }
    }
    out.push_str(&word[prev..]);
    out
}

/// Measures the exact horizontal advance of `&run.text[word_start..word_start + stripped_len]`
/// using the already-shaped glyphs inside `run`. Returns `f32::INFINITY` if the split falls
/// strictly inside a multi-character glyph cluster (e.g. a ligature) so we never corrupt shaping.
fn measure_word_prefix_advance(
    run: &ShapedGlyphRun,
    word_start: usize,
    stripped_len: usize,
) -> f32 {
    let split_byte = word_start + stripped_len;
    let mut adv = 0.0_f32;
    for g in &run.glyphs {
        if g.text_range.end <= word_start {
            continue;
        }
        if g.text_range.start < split_byte && g.text_range.end > split_byte {
            return f32::INFINITY;
        }
        if g.text_range.end <= split_byte {
            adv += g.x_advance;
        }
    }
    adv
}

fn split_run_at_byte(
    run: &ShapedGlyphRun,
    split_byte: usize,
) -> Option<(ShapedGlyphRun, ShapedGlyphRun)> {
    if split_byte == 0 || split_byte >= run.text.len() || !run.text.is_char_boundary(split_byte) {
        return None;
    }
    if run
        .glyphs
        .iter()
        .any(|g| g.text_range.start < split_byte && g.text_range.end > split_byte)
    {
        return None;
    }

    let mut left_glyphs = Vec::new();
    let mut right_glyphs = Vec::new();
    let mut left_adv = 0.0_f32;
    let mut right_adv = 0.0_f32;
    for g in &run.glyphs {
        if g.text_range.end <= split_byte {
            left_adv += g.x_advance;
            left_glyphs.push(g.clone());
        } else {
            right_adv += g.x_advance;
            right_glyphs.push(ShapedGlyph {
                glyph_id: g.glyph_id,
                x_advance: g.x_advance,
                x_offset: g.x_offset,
                y_offset: g.y_offset,
                text_range: (g.text_range.start - split_byte)..(g.text_range.end - split_byte),
            });
        }
    }
    if left_glyphs.is_empty() || right_glyphs.is_empty() {
        return None;
    }

    let left = ShapedGlyphRun {
        font: run.font.clone(),
        font_size: run.font_size,
        color: run.color,
        x_offset: run.x_offset,
        baseline_offset: run.baseline_offset,
        advance: Pt(left_adv),
        text: run.text[..split_byte].to_owned(),
        glyphs: left_glyphs,
        decorations: run.decorations,
        visible: run.visible,
        cmyk_color: run.cmyk_color,
        text_shadows: run.text_shadows.clone(),
        link_href: run.link_href.clone(),
        struct_node: run.struct_node,
        link_struct_node: run.link_struct_node,
    };
    let right = ShapedGlyphRun {
        font: run.font.clone(),
        font_size: run.font_size,
        color: run.color,
        x_offset: Pt(0.0),
        baseline_offset: run.baseline_offset,
        advance: Pt(right_adv),
        text: run.text[split_byte..].to_owned(),
        glyphs: right_glyphs,
        decorations: run.decorations,
        visible: run.visible,
        cmyk_color: run.cmyk_color,
        text_shadows: run.text_shadows.clone(),
        link_href: run.link_href.clone(),
        struct_node: run.struct_node,
        link_struct_node: run.link_struct_node,
    };
    Some((left, right))
}

fn line_right_edge(line: &ShapedLine) -> f32 {
    line.runs
        .iter()
        .map(|r| r.x_offset.raw() + r.advance.raw())
        .fold(0.0_f32, f32::max)
}

fn line_content_width(line: &ShapedLine) -> f32 {
    line.runs.iter().map(|r| r.advance.raw()).sum()
}

/// Remaps soft-hyphen byte offsets recorded in pre-collapse `raw` text into
/// exact byte offsets inside `parley`'s post-collapse `collapsed` text.
fn remap_soft_hyphen_offsets(raw: &str, collapsed: &str, raw_positions: &[usize]) -> Vec<usize> {
    if raw_positions.is_empty() {
        return Vec::new();
    }
    if raw == collapsed {
        return raw_positions.to_vec();
    }

    let mut out = Vec::with_capacity(raw_positions.len());
    let mut raw_iter = raw.char_indices().peekable();
    let mut col_iter = collapsed.char_indices().peekable();
    let mut pos_idx = 0usize;
    let mut last_col_pos = 0usize;

    while let Some(&(r_idx, r_ch)) = raw_iter.peek() {
        while pos_idx < raw_positions.len() && raw_positions[pos_idx] <= r_idx {
            if raw_positions[pos_idx] == r_idx {
                let col_pos = col_iter.peek().map_or(collapsed.len(), |&(c_idx, _)| c_idx);
                out.push(col_pos);
            }
            pos_idx += 1;
        }
        if pos_idx >= raw_positions.len() {
            break;
        }

        if let Some(&(c_idx, c_ch)) = col_iter.peek() {
            if r_ch == c_ch || (c_ch == ' ' && r_ch.is_whitespace()) {
                last_col_pos = c_idx + c_ch.len_utf8();
                raw_iter.next();
                col_iter.next();
            } else {
                // Leading, repeated, or trailing whitespace skipped by `WhiteSpaceCollapse`.
                raw_iter.next();
            }
        } else {
            break;
        }
    }

    while pos_idx < raw_positions.len() {
        if raw_positions[pos_idx] == raw.len() {
            out.push(last_col_pos.min(collapsed.len()));
        }
        pos_idx += 1;
    }

    out.dedup();
    out
}

/// Measures a `split_at_best_hyphen` candidate against `run`'s shaped glyphs.
///
/// `split_at_best_hyphen` appends a synthetic trailing `'-'` whenever the break
/// prefix did not already end with a hard hyphen (`'-'` or `'\u{2010}'`), so we
/// check whether `raw_word` starts with the stripped candidate before treating a
/// trailing `'-'` as an existing hard hyphen.
fn measure_hyphen_candidate(
    run: &ShapedGlyphRun,
    raw_word: &str,
    word_start: usize,
    candidate: &str,
    hyphen_advance: f32,
) -> f32 {
    let stripped = strip_soft_hyphens(candidate);
    let (prefix_len, added_hyphen) = if raw_word.starts_with(stripped.as_str()) {
        (stripped.len(), false)
    } else if let Some(base) = stripped.strip_suffix('-') {
        (base.len(), true)
    } else {
        (stripped.len(), false)
    };
    let adv = measure_word_prefix_advance(run, word_start, prefix_len);
    if added_hyphen {
        adv + hyphen_advance
    } else {
        adv
    }
}

fn realign_line_runs(line: &mut ShapedLine, wrap_width: f32, align: TextAlign, indent: f32) {
    let total_w = line_content_width(line);
    let slack = (wrap_width - total_w - indent).max(0.0);
    let mut x = match align {
        TextAlign::Right | TextAlign::End => slack,
        TextAlign::Center => indent + slack * 0.5,
        TextAlign::Start | TextAlign::Left | TextAlign::Justify => indent,
    };
    for run in &mut line.runs {
        run.x_offset = Pt(x);
        x += run.advance.raw();
    }
}

fn realign_line_preserving_gaps(
    line: &mut ShapedLine,
    wrap_width: f32,
    align: TextAlign,
    indent: f32,
) {
    let Some(first) = line.runs.first() else {
        return;
    };
    let min_x = first.x_offset.raw();
    let max_x = line_right_edge(line);
    let visual_w = (max_x - min_x).max(0.0);
    let slack = (wrap_width - visual_w - indent).max(0.0);
    let target_start = match align {
        TextAlign::Right | TextAlign::End => slack,
        TextAlign::Center => indent + slack * 0.5,
        TextAlign::Start | TextAlign::Left | TextAlign::Justify => indent,
    };
    let delta = target_start - min_x;
    if delta.abs() > 1e-4 {
        for run in &mut line.runs {
            run.x_offset = Pt(run.x_offset.raw() + delta);
        }
    }
}

fn find_word_abs_start(full_text: &str, cursor: usize, needle: &str) -> Option<usize> {
    if needle.is_empty() || cursor > full_text.len() {
        return None;
    }
    full_text[cursor..].find(needle).map(|rel| cursor + rel)
}

fn trim_leading_whitespace_from_line(line: &mut ShapedLine) {
    while let Some(first) = line.runs.first_mut() {
        let ws_bytes = first
            .text
            .char_indices()
            .find(|(_, ch)| !ch.is_whitespace())
            .map_or(first.text.len(), |(idx, _)| idx);
        if ws_bytes == 0 {
            break;
        }
        if ws_bytes >= first.text.len() {
            line.runs.remove(0);
            continue;
        }
        if let Some((_, right)) = split_run_at_byte(first, ws_bytes) {
            *first = right;
        }
        break;
    }
}

fn is_already_hyphenated(prefix: &str) -> bool {
    prefix.ends_with('-') || prefix.ends_with('\u{2010}')
}

#[allow(clippy::too_many_arguments)]
fn try_split_overflowing_line(
    entry: &ShapedLineEntry,
    wrap_width: f32,
    lang: Option<&str>,
    mode: HyphensMode,
    shy_positions: &[usize],
    full_text: &str,
    search_cursor: &mut usize,
    hyphen_glyph: &SpecialGlyph,
) -> Option<(ShapedLineEntry, ShapedLineEntry)> {
    let right_edge = line_right_edge(&entry.line);
    if right_edge <= wrap_width + 0.05 {
        return None;
    }

    let mut run_idx_hit = None;
    let mut split_byte_hit = 0usize;
    let mut append_hyphen = true;
    let mut local_cursor = *search_cursor;

    for (r_idx, run) in entry.line.runs.iter().enumerate() {
        let run_abs_start = find_word_abs_start(full_text, local_cursor, &run.text);
        if let Some(pos) = run_abs_start {
            local_cursor = pos;
        }
        if run.x_offset.raw() + run.advance.raw() <= wrap_width + 0.05 {
            if let Some(pos) = run_abs_start {
                local_cursor = pos + run.text.len();
            }
            continue;
        }

        let word_abs_base = run_abs_start.unwrap_or(local_cursor);
        let word_start = run
            .text
            .char_indices()
            .find(|(_, ch)| !ch.is_whitespace())
            .map_or(0, |(idx, _)| idx);
        let word_end = run
            .text
            .char_indices()
            .skip_while(|(idx, _)| *idx < word_start)
            .find(|(_, ch)| ch.is_whitespace())
            .map_or(run.text.len(), |(idx, _)| idx);

        let raw_word = &run.text[word_start..word_end];
        if raw_word.is_empty() {
            continue;
        }
        let word_with_shy =
            reconstruct_with_soft_hyphens(raw_word, word_abs_base + word_start, shy_positions);
        let avail_w = (wrap_width - run.x_offset.raw()).max(0.0);

        let best = split_at_best_hyphen(&word_with_shy, avail_w, lang, mode, |candidate| {
            measure_hyphen_candidate(run, raw_word, word_start, candidate, hyphen_glyph.advance)
        });

        if let Some((prefix_with_shy, _)) = best {
            let stripped_prefix_len = strip_soft_hyphens(prefix_with_shy).len();
            let split_byte = word_start + stripped_prefix_len;
            if split_byte > word_start && split_byte < run.text.len() {
                run_idx_hit = Some(r_idx);
                split_byte_hit = split_byte;
                append_hyphen = !is_already_hyphenated(&run.text[..split_byte]);
                *search_cursor = word_abs_base + split_byte;
                break;
            }
        }
    }

    let r_idx = run_idx_hit?;
    let (left_run, right_run) = split_run_at_byte(&entry.line.runs[r_idx], split_byte_hit)?;

    let mut head_runs = entry.line.runs[..r_idx].to_vec();
    let hyphen_x = left_run.x_offset.raw() + left_run.advance.raw();
    let template = left_run.clone();
    head_runs.push(left_run);
    if append_hyphen {
        head_runs.push(make_run_from_special(
            hyphen_glyph,
            hyphen_x,
            Some(&template),
            entry.line.baseline,
        ));
    }

    let mut tail_runs = Vec::with_capacity(entry.line.runs.len() - r_idx);
    tail_runs.push(right_run);
    tail_runs.extend_from_slice(&entry.line.runs[r_idx + 1..]);

    let mut tail_line = ShapedLine {
        height: entry.line.height,
        baseline: entry.line.baseline,
        runs: tail_runs,
    };
    trim_leading_whitespace_from_line(&mut tail_line);

    let head = ShapedLineEntry {
        line: ShapedLine {
            height: entry.line.height,
            baseline: entry.line.baseline,
            runs: head_runs,
        },
        footnotes: entry.footnotes.clone(),
    };
    let tail = ShapedLineEntry {
        line: tail_line,
        footnotes: Vec::new(),
    };
    Some((head, tail))
}

#[allow(clippy::too_many_arguments)]
fn try_pull_up_hyphen(
    cur: &mut ShapedLineEntry,
    next: &mut ShapedLineEntry,
    wrap_width: f32,
    cur_indent: f32,
    lang: Option<&str>,
    mode: HyphensMode,
    align: TextAlign,
    block_font_size: Pt,
    shy_positions: &[usize],
    full_text: &str,
    next_cursor: usize,
    hyphen_glyph: &SpecialGlyph,
) -> bool {
    // Skip pull-up on justified lines so Parley's inter-word spacing stays exact.
    if align == TextAlign::Justify {
        return false;
    }
    let Some(first_next_run) = next.line.runs.first() else {
        return false;
    };
    let cur_min_x = cur.line.runs.first().map_or(0.0, |r| r.x_offset.raw());
    let cur_visual_w = if cur.line.runs.is_empty() {
        0.0
    } else {
        (line_right_edge(&cur.line) - cur_min_x).max(0.0)
    };
    let cur_ends_with_ws = cur
        .line
        .runs
        .last()
        .is_some_and(|r| r.text.ends_with(char::is_whitespace));
    let space_w = if cur.line.runs.is_empty() || cur_ends_with_ws {
        0.0
    } else {
        block_font_size.raw() * 0.25
    };
    let slack = wrap_width - cur_indent - cur_visual_w - space_w;
    if slack <= hyphen_glyph.advance + 1.0 {
        return false;
    }

    let word_start = first_next_run
        .text
        .char_indices()
        .find(|(_, ch)| !ch.is_whitespace())
        .map_or(0, |(idx, _)| idx);
    let word_end = first_next_run
        .text
        .char_indices()
        .skip_while(|(idx, _)| *idx < word_start)
        .find(|(_, ch)| ch.is_whitespace())
        .map_or(first_next_run.text.len(), |(idx, _)| idx);
    let raw_word = &first_next_run.text[word_start..word_end];
    if raw_word.is_empty() {
        return false;
    }

    let abs_base =
        find_word_abs_start(full_text, next_cursor, &first_next_run.text).unwrap_or(next_cursor);
    // Do not pull up across an explicit hard line break `\n`.
    if abs_base > 0 && full_text.as_bytes().get(abs_base - 1) == Some(&b'\n') {
        return false;
    }

    let word_with_shy =
        reconstruct_with_soft_hyphens(raw_word, abs_base + word_start, shy_positions);
    let best = split_at_best_hyphen(&word_with_shy, slack, lang, mode, |candidate| {
        measure_hyphen_candidate(
            first_next_run,
            raw_word,
            word_start,
            candidate,
            hyphen_glyph.advance,
        )
    });

    let Some((prefix_with_shy, _)) = best else {
        return false;
    };
    let stripped_len = strip_soft_hyphens(prefix_with_shy).len();
    let split_byte = word_start + stripped_len;
    let Some((mut left_run, right_run)) = split_run_at_byte(first_next_run, split_byte) else {
        return false;
    };

    let append_hyphen = !is_already_hyphenated(&left_run.text);
    let insert_x = if cur.line.runs.is_empty() {
        cur_indent
    } else {
        line_right_edge(&cur.line) + space_w
    };
    left_run.x_offset = Pt(insert_x);
    let template = left_run.clone();
    let hyphen_x = insert_x + left_run.advance.raw();
    cur.line.runs.push(left_run);
    if append_hyphen {
        cur.line.runs.push(make_run_from_special(
            hyphen_glyph,
            hyphen_x,
            Some(&template),
            cur.line.baseline,
        ));
    }
    realign_line_preserving_gaps(&mut cur.line, wrap_width, align, cur_indent);

    next.line.runs[0] = right_run;
    realign_line_runs(&mut next.line, wrap_width, align, 0.0);
    true
}

#[allow(clippy::too_many_arguments)]
fn apply_hyphenation_to_lines(
    entries: Vec<ShapedLineEntry>,
    wrap_width: f32,
    first_line_indent: f32,
    lang: Option<&str>,
    mode: HyphensMode,
    align: TextAlign,
    block_font_size: Pt,
    shy_positions: &[usize],
    full_text: &str,
    hyphen_glyph: &SpecialGlyph,
) -> Vec<ShapedLineEntry> {
    if entries.is_empty() {
        return entries;
    }

    // Step 1: Split any line that still overflows `wrap_width` (bounded iterations).
    let mut out: Vec<ShapedLineEntry> = Vec::with_capacity(entries.len());
    let mut cursor = 0usize;
    for entry in entries {
        let mut pending = entry;
        let mut splits = 0usize;
        while splits < 32 {
            let line_indent = if out.is_empty() {
                first_line_indent
            } else {
                0.0
            };
            if let Some((head, tail)) = try_split_overflowing_line(
                &pending,
                wrap_width,
                lang,
                mode,
                shy_positions,
                full_text,
                &mut cursor,
                hyphen_glyph,
            ) {
                let mut h = head;
                realign_line_runs(&mut h.line, wrap_width, align, line_indent);
                out.push(h);
                pending = tail;
                realign_line_runs(&mut pending.line, wrap_width, align, 0.0);
                splits += 1;
            } else {
                break;
            }
        }
        out.push(pending);
    }

    // Step 2: Greedy pull-up of hyphenated prefix from line `i + 1` into remaining slack on line `i`.
    let mut line_cursor = 0usize;
    for i in 0..out.len().saturating_sub(1) {
        if let Some(first_run) = out[i].line.runs.first() {
            if let Some(pos) = find_word_abs_start(full_text, line_cursor, &first_run.text) {
                line_cursor = pos;
            }
        }
        let next_cursor = out[i].line.runs.iter().fold(line_cursor, |acc, r| {
            find_word_abs_start(full_text, acc, &r.text).map_or(acc, |p| p + r.text.len())
        });
        let cur_indent = if i == 0 { first_line_indent } else { 0.0 };
        let (left_slice, right_slice) = out.split_at_mut(i + 1);
        let _ = try_pull_up_hyphen(
            &mut left_slice[i],
            &mut right_slice[0],
            wrap_width,
            cur_indent,
            lang,
            mode,
            align,
            block_font_size,
            shy_positions,
            full_text,
            next_cursor,
            hyphen_glyph,
        );
    }

    out
}

// ---------------------------------------------------------------------------
// `text-overflow: ellipsis` post-pass
// ---------------------------------------------------------------------------

fn apply_ellipsis_to_lines(
    entries: &mut [ShapedLineEntry],
    wrap_width: f32,
    ellipsis: &SpecialGlyph,
) {
    let budget = (wrap_width - ellipsis.advance).max(0.0);

    for entry in entries {
        if line_right_edge(&entry.line) <= wrap_width + 0.05 {
            continue;
        }
        let mut new_runs: Vec<ShapedGlyphRun> = Vec::new();
        let mut used_x = 0.0_f32;
        let mut last_template: Option<ShapedGlyphRun> = None;

        for run in &entry.line.runs {
            let run_start = run.x_offset.raw();
            if run_start >= budget {
                last_template = last_template.or_else(|| Some(run.clone()));
                break;
            }
            if run_start + run.advance.raw() <= budget {
                used_x = run_start + run.advance.raw();
                last_template = Some(run.clone());
                new_runs.push(run.clone());
                continue;
            }

            // Partially keep glyphs that fit within `budget`.
            let mut local_x = run_start;
            let mut kept_glyphs = Vec::new();
            let mut max_byte = 0usize;
            for g in &run.glyphs {
                if local_x + g.x_advance > budget {
                    break;
                }
                local_x += g.x_advance;
                max_byte = max_byte.max(g.text_range.end);
                kept_glyphs.push(g.clone());
            }
            if kept_glyphs.is_empty() {
                last_template = last_template.or_else(|| Some(run.clone()));
            } else {
                let text_end = floor_char_boundary(&run.text, max_byte);
                let mut truncated = run.clone();
                run.text[..text_end].clone_into(&mut truncated.text);
                truncated.glyphs = kept_glyphs;
                truncated.advance = Pt(local_x - run_start);
                used_x = local_x;
                last_template = Some(truncated.clone());
                new_runs.push(truncated);
            }
            break;
        }

        new_runs.push(make_run_from_special(
            ellipsis,
            used_x,
            last_template.as_ref(),
            entry.line.baseline,
        ));
        entry.line.runs = new_runs;
    }
}

// ---------------------------------------------------------------------------
// `::first-letter` and `::first-line` helpers
// ---------------------------------------------------------------------------

fn is_first_letter_punct(ch: char) -> bool {
    ch.is_ascii_punctuation()
        || matches!(
            ch,
            '“' | '‘'
                | '”'
                | '’'
                | '«'
                | '»'
                | '‹'
                | '›'
                | '„'
                | '‚'
                | '「'
                | '」'
                | '『'
                | '』'
                | '（'
                | '）'
                | '［'
                | '］'
                | '｛'
                | '｝'
                | '—'
                | '–'
                | '¡'
                | '¿'
        )
}

fn is_combining_mark(ch: char) -> bool {
    matches!(ch, '\u{0300}'..='\u{036F}' | '\u{1AB0}'..='\u{1AFF}' | '\u{20D0}'..='\u{20FF}')
}

/// Returns `(leading_ws_end, first_letter_end)` byte indices in `text` per CSS
/// Pseudo-Elements Level 4 (leading punctuation + first alphanumeric + combining marks).
fn split_first_letter_range(text: &str) -> Option<(usize, usize)> {
    let mut chars = text.char_indices().peekable();
    let mut ws_end = 0usize;
    while let Some(&(idx, ch)) = chars.peek() {
        if ch.is_whitespace() {
            ws_end = idx + ch.len_utf8();
            chars.next();
        } else {
            break;
        }
    }

    let mut saw_letter = false;
    let mut end = ws_end;
    for (idx, ch) in chars {
        if !saw_letter {
            if is_first_letter_punct(ch) {
                end = idx + ch.len_utf8();
            } else if ch.is_alphanumeric() {
                saw_letter = true;
                end = idx + ch.len_utf8();
            } else {
                return None;
            }
        } else if is_combining_mark(ch) {
            end = idx + ch.len_utf8();
        } else {
            break;
        }
    }

    if saw_letter {
        Some((ws_end, end))
    } else {
        None
    }
}

fn merge_pseudo_text_style(base: &ComputedStyle, pseudo: &ComputedStyle) -> ComputedStyle {
    let mut merged = base.clone();
    merged.color = pseudo.color;
    merged.cmyk_color = pseudo.cmyk_color;
    merged.font_family = Arc::clone(&pseudo.font_family);
    merged.font_size = pseudo.font_size;
    merged.font_weight = pseudo.font_weight;
    merged.font_style = pseudo.font_style;
    merged.line_height = pseudo.line_height;
    merged.letter_spacing = pseudo.letter_spacing;
    merged.word_spacing = pseudo.word_spacing;
    merged.text_transform = pseudo.text_transform;
    merged.text_decoration = pseudo.text_decoration;
    merged
        .font_feature_settings
        .clone_from(&pseudo.font_feature_settings);
    merged.font_variant_numeric = pseudo.font_variant_numeric;
    merged.vertical_align = pseudo.vertical_align;
    merged.hyphens = pseudo.hyphens;
    merged
}

fn apply_first_letter_to_items(
    items: &[InlineItem],
    first_letter_style: &ComputedStyle,
) -> (Vec<InlineItem>, Option<Range<usize>>) {
    let mut out = Vec::with_capacity(items.len() + 2);
    let mut applied = false;
    let mut fl_byte_range = None;
    let mut emitted_bytes = 0usize;

    for item in items {
        if applied {
            out.push(item.clone());
            continue;
        }
        if let InlineItem::Text {
            text,
            style,
            preserve_whitespace,
            decorations,
            inline_opacity,
            link_href,
            struct_node,
            link_struct_node,
        } = item
        {
            if let Some((ws_end, fl_end)) = split_first_letter_range(text) {
                applied = true;
                if ws_end > 0 {
                    out.push(InlineItem::Text {
                        text: text[..ws_end].to_owned(),
                        style: style.clone(),
                        preserve_whitespace: *preserve_whitespace,
                        decorations: *decorations,
                        inline_opacity: *inline_opacity,
                        link_href: link_href.clone(),
                        struct_node: *struct_node,
                        link_struct_node: *link_struct_node,
                    });
                    emitted_bytes += ws_end;
                }
                let fl_text = &text[ws_end..fl_end];
                let fl_merged = merge_pseudo_text_style(style, first_letter_style);
                let fl_dec = decorations.merge_with(
                    first_letter_style.text_decoration,
                    fl_merged.color,
                    *inline_opacity,
                );
                fl_byte_range = Some(emitted_bytes..(emitted_bytes + fl_text.len()));
                emitted_bytes += fl_text.len();
                out.push(InlineItem::Text {
                    text: fl_text.to_owned(),
                    style: fl_merged,
                    preserve_whitespace: *preserve_whitespace,
                    decorations: fl_dec,
                    inline_opacity: *inline_opacity,
                    link_href: link_href.clone(),
                    struct_node: *struct_node,
                    link_struct_node: *link_struct_node,
                });
                if fl_end < text.len() {
                    let rest = &text[fl_end..];
                    emitted_bytes += rest.len();
                    out.push(InlineItem::Text {
                        text: rest.to_owned(),
                        style: style.clone(),
                        preserve_whitespace: *preserve_whitespace,
                        decorations: *decorations,
                        inline_opacity: *inline_opacity,
                        link_href: link_href.clone(),
                        struct_node: *struct_node,
                        link_struct_node: *link_struct_node,
                    });
                }
                continue;
            }
            emitted_bytes += text.len();
        }
        out.push(item.clone());
    }

    (out, fl_byte_range)
}

fn count_line_chars(entry: &ShapedLineEntry) -> usize {
    entry.line.runs.iter().map(|r| r.text.chars().count()).sum()
}

fn count_collapsed_chars_and_split(
    text: &str,
    remaining: usize,
    preserve_ws: bool,
    prev_was_ws: &mut bool,
) -> (usize, Option<usize>) {
    let mut consumed = 0usize;
    for (idx, ch) in text.char_indices() {
        if consumed >= remaining {
            return (consumed, Some(idx));
        }
        if preserve_ws || !ch.is_whitespace() {
            consumed += 1;
            *prev_was_ws = false;
        } else if !*prev_was_ws {
            consumed += 1;
            *prev_was_ws = true;
        }
    }
    (consumed, None)
}

fn apply_first_line_to_items(
    items: &[InlineItem],
    first_line_style: &ComputedStyle,
    first_line_end_chars: usize,
    skip_first_letter_bytes: Option<&Range<usize>>,
) -> Vec<InlineItem> {
    let mut out = Vec::with_capacity(items.len() + 2);
    let mut seen_chars = 0usize;
    let mut seen_bytes = 0usize;
    // Leading collapsible whitespace is dropped by Parley, so start in the "after whitespace" state.
    let mut prev_was_ws = true;

    for item in items {
        if let InlineItem::Text {
            text,
            style,
            preserve_whitespace,
            decorations,
            inline_opacity,
            link_href,
            struct_node,
            link_struct_node,
        } = item
        {
            let item_byte_start = seen_bytes;
            let item_byte_end = seen_bytes + text.len();
            seen_bytes = item_byte_end;
            let preserve_ws = *preserve_whitespace || style.white_space.preserves_spaces();

            // Preserve `::first-letter` styling untouched when it precedes `::first-line`.
            if let Some(fl_range) = skip_first_letter_bytes {
                if item_byte_start >= fl_range.start && item_byte_end <= fl_range.end {
                    let (consumed, _) = count_collapsed_chars_and_split(
                        text,
                        usize::MAX,
                        preserve_ws,
                        &mut prev_was_ws,
                    );
                    seen_chars += consumed;
                    out.push(item.clone());
                    continue;
                }
            }

            if seen_chars >= first_line_end_chars {
                out.push(item.clone());
                continue;
            }

            let remaining = first_line_end_chars - seen_chars;
            let (consumed, split_opt) =
                count_collapsed_chars_and_split(text, remaining, preserve_ws, &mut prev_was_ws);
            let fl_merged = merge_pseudo_text_style(style, first_line_style);
            let fl_dec = decorations.merge_with(
                first_line_style.text_decoration,
                fl_merged.color,
                *inline_opacity,
            );

            if let Some(split_byte) = split_opt {
                seen_chars += consumed;
                if split_byte > 0 {
                    out.push(InlineItem::Text {
                        text: text[..split_byte].to_owned(),
                        style: fl_merged,
                        preserve_whitespace: *preserve_whitespace,
                        decorations: fl_dec,
                        inline_opacity: *inline_opacity,
                        link_href: link_href.clone(),
                        struct_node: *struct_node,
                        link_struct_node: *link_struct_node,
                    });
                }
                if split_byte < text.len() {
                    out.push(InlineItem::Text {
                        text: text[split_byte..].to_owned(),
                        style: style.clone(),
                        preserve_whitespace: *preserve_whitespace,
                        decorations: *decorations,
                        inline_opacity: *inline_opacity,
                        link_href: link_href.clone(),
                        struct_node: *struct_node,
                        link_struct_node: *link_struct_node,
                    });
                }
            } else {
                seen_chars += consumed;
                out.push(InlineItem::Text {
                    text: text.clone(),
                    style: fl_merged,
                    preserve_whitespace: *preserve_whitespace,
                    decorations: fl_dec,
                    inline_opacity: *inline_opacity,
                    link_href: link_href.clone(),
                    struct_node: *struct_node,
                    link_struct_node: *link_struct_node,
                });
            }
        } else {
            out.push(item.clone());
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use charta_css::FontFeatureSetting;

    fn make_text_item(text: &str, style: &ComputedStyle) -> InlineItem {
        InlineItem::Text {
            text: text.to_owned(),
            style: style.clone(),
            preserve_whitespace: false,
            decorations: ActiveDecorations::default(),
            inline_opacity: 1.0,
            link_href: None,
            struct_node: None,
            link_struct_node: None,
        }
    }

    fn test_contexts() -> (ParleyFontContext, LayoutContext<TextBrush>) {
        let mut font_cx = crate::FontContext::new();
        let parley_fcx = font_cx.as_parley_mut().clone();
        (parley_fcx, LayoutContext::new())
    }

    #[test]
    fn build_font_features_maps_variant_numeric_and_allows_override() {
        let mut style = ComputedStyle::default();
        assert_eq!(build_font_features(&style), [] as [FontFeature; 0]);

        style.font_variant_numeric.spacing = Some(NumericSpacing::TabularNums);
        style.font_variant_numeric.figure = Some(NumericFigure::OldstyleNums);
        style.font_variant_numeric.fraction = Some(NumericFraction::DiagonalFractions);
        style.font_variant_numeric.slashed_zero = true;
        style.font_feature_settings = vec![
            FontFeatureSetting {
                tag: *b"tnum",
                value: 0,
            },
            FontFeatureSetting {
                tag: *b"liga",
                value: 0,
            },
        ];

        let feats = build_font_features(&style);
        assert!(feats.contains(&FontFeature::new(Tag::new(b"tnum"), 0)));
        assert!(feats.contains(&FontFeature::new(Tag::new(b"onum"), 1)));
        assert!(feats.contains(&FontFeature::new(Tag::new(b"frac"), 1)));
        assert!(feats.contains(&FontFeature::new(Tag::new(b"zero"), 1)));
        assert!(feats.contains(&FontFeature::new(Tag::new(b"liga"), 0)));
        assert!(!feats.contains(&FontFeature::new(Tag::new(b"tnum"), 1)));
    }

    #[test]
    fn word_spacing_increases_line_advance() {
        let (mut fcx, mut lcx) = test_contexts();
        let normal = ComputedStyle {
            font_size: Pt(12.0),
            ..ComputedStyle::default()
        };
        let mut spaced = normal.clone();
        spaced.word_spacing = Pt(10.0);

        let lines_normal = shape_inline_items(
            &[make_text_item("one two three", &normal)],
            &normal,
            Pt(400.0),
            &mut fcx,
            &mut lcx,
        );
        let lines_spaced = shape_inline_items(
            &[make_text_item("one two three", &spaced)],
            &spaced,
            Pt(400.0),
            &mut fcx,
            &mut lcx,
        );

        let w_normal = line_right_edge(&lines_normal[0]);
        let w_spaced = line_right_edge(&lines_spaced[0]);
        assert!(
            w_spaced > w_normal + 15.0,
            "expected word-spacing: 10pt to widen 'one two three' by ~20pt (got {w_normal} -> {w_spaced})"
        );
    }

    #[test]
    fn hyphens_none_strips_soft_hyphens_without_breaking() {
        let (mut fcx, mut lcx) = test_contexts();
        let style = ComputedStyle {
            font_size: Pt(12.0),
            hyphens: Hyphens::None,
            ..ComputedStyle::default()
        };

        let lines = shape_inline_items(
            &[make_text_item(
                "doc\u{00AD}u\u{00AD}men\u{00AD}ta\u{00AD}tion",
                &style,
            )],
            &style,
            Pt(60.0),
            &mut fcx,
            &mut lcx,
        );
        assert_eq!(lines.len(), 1);
        let rendered: String = lines[0].runs.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(rendered, "documentation");
        assert!(!rendered.contains(SOFT_HYPHEN));
    }

    #[test]
    fn hyphens_auto_splits_overflowing_word_with_visible_hyphen() {
        let (mut fcx, mut lcx) = test_contexts();
        let style = ComputedStyle {
            font_size: Pt(12.0),
            hyphens: Hyphens::Auto,
            lang: Some(Arc::from("en-US")),
            ..ComputedStyle::default()
        };

        let lines = shape_inline_items(
            &[make_text_item("internationalization", &style)],
            &style,
            Pt(70.0),
            &mut fcx,
            &mut lcx,
        );
        assert!(
            lines.len() >= 2,
            "expected 'internationalization' to hyphenate across >=2 lines at 70pt, got {}",
            lines.len()
        );
        let first_text: String = lines[0].runs.iter().map(|r| r.text.as_str()).collect();
        assert!(
            first_text.ends_with('-'),
            "expected first broken line to end with '-', got {first_text:?}"
        );
        let joined: String = lines
            .iter()
            .flat_map(|l| l.runs.iter().map(|r| r.text.as_str()))
            .collect();
        assert_eq!(joined.replace('-', ""), "internationalization");
    }

    #[test]
    fn hyphens_manual_breaks_at_soft_hyphen_when_overflowing() {
        let (mut fcx, mut lcx) = test_contexts();
        let style = ComputedStyle {
            font_size: Pt(12.0),
            hyphens: Hyphens::Manual,
            ..ComputedStyle::default()
        };

        let lines = shape_inline_items(
            &[make_text_item(
                "frag\u{00AD}men\u{00AD}ta\u{00AD}tion",
                &style,
            )],
            &style,
            Pt(55.0),
            &mut fcx,
            &mut lcx,
        );
        assert!(lines.len() >= 2);
        let first_text: String = lines[0].runs.iter().map(|r| r.text.as_str()).collect();
        assert!(first_text.ends_with('-'), "got {first_text:?}");
        assert!(!first_text.contains(SOFT_HYPHEN));
    }

    #[test]
    fn text_overflow_ellipsis_truncates_single_line_to_width() {
        let (mut fcx, mut lcx) = test_contexts();
        let style = ComputedStyle {
            font_size: Pt(12.0),
            white_space: WhiteSpace::NoWrap,
            overflow_x: Overflow::Hidden,
            text_overflow: TextOverflow::Ellipsis,
            ..ComputedStyle::default()
        };

        let max_w = Pt(80.0);
        let lines = shape_inline_items(
            &[make_text_item(
                "This is a very long heading that must truncate cleanly",
                &style,
            )],
            &style,
            max_w,
            &mut fcx,
            &mut lcx,
        );
        assert_eq!(lines.len(), 1);
        let text: String = lines[0].runs.iter().map(|r| r.text.as_str()).collect();
        assert!(
            text.ends_with('\u{2026}') || text.ends_with("..."),
            "expected ellipsis suffix, got {text:?}"
        );
        let right = line_right_edge(&lines[0]);
        assert!(
            right <= max_w.raw() + 0.5,
            "expected ellipsized line width ({right}) <= max_width ({})",
            max_w.raw()
        );
    }

    #[test]
    fn first_letter_range_includes_opening_punctuation_and_accent() {
        assert_eq!(split_first_letter_range("Hello"), Some((0, 1)));
        assert_eq!(split_first_letter_range("  “Hello"), Some((2, 6)));
        assert_eq!(split_first_letter_range("e\u{0301}clair"), Some((0, 3)));
        assert_eq!(split_first_letter_range("   "), None);
    }

    #[test]
    fn pseudo_first_letter_and_first_line_style_runs() {
        let (mut fcx, mut lcx) = test_contexts();
        let block = ComputedStyle {
            font_size: Pt(12.0),
            color: Color::BLACK,
            ..ComputedStyle::default()
        };

        let mut fl = block.clone();
        fl.font_size = Pt(28.0);
        fl.color = Color::rgba(200, 0, 0, 255);

        let mut fline = block.clone();
        fline.color = Color::rgba(0, 0, 200, 255);

        let items = [make_text_item(
            "Typography matters across every single paginated line of a book.",
            &block,
        )];
        let entries = shape_inline_entries_with_pseudos(
            &items,
            &block,
            false,
            Pt(140.0),
            Some(&fl),
            Some(&fline),
            &mut fcx,
            &mut lcx,
        );
        assert!(entries.len() >= 2, "expected multi-line wrap");
        let first_run = &entries[0].line.runs[0];
        assert!(first_run.text.starts_with('T'));
        assert_eq!(first_run.color, fl.color);
        assert!((first_run.font_size.raw() - 28.0).abs() < 0.01);
        assert!(entries[0].line.runs.iter().any(|r| r.color == fline.color));
        assert!(entries[1].line.runs.iter().all(|r| r.color == Color::BLACK));
    }

    #[test]
    fn hyphens_auto_handles_non_ascii_french_and_german_words() {
        let (mut fcx, mut lcx) = test_contexts();

        let fr_style = ComputedStyle {
            font_size: Pt(12.0),
            hyphens: Hyphens::Auto,
            lang: Some(Arc::from("fr-FR")),
            ..ComputedStyle::default()
        };
        let fr_lines = shape_inline_items(
            &[make_text_item("accessibilité", &fr_style)],
            &fr_style,
            Pt(45.0),
            &mut fcx,
            &mut lcx,
        );
        assert!(
            fr_lines.len() >= 2,
            "expected French 'accessibilité' to hyphenate at 45pt, got {}",
            fr_lines.len()
        );
        let fr_first: String = fr_lines[0].runs.iter().map(|r| r.text.as_str()).collect();
        assert!(fr_first.ends_with('-'), "got {fr_first:?}");
        let fr_joined: String = fr_lines
            .iter()
            .flat_map(|l| l.runs.iter().map(|r| r.text.as_str()))
            .collect();
        assert_eq!(fr_joined.replace('-', ""), "accessibilité");

        let de_style = ComputedStyle {
            font_size: Pt(12.0),
            hyphens: Hyphens::Auto,
            lang: Some(Arc::from("de-DE")),
            ..ComputedStyle::default()
        };
        let de_lines = shape_inline_items(
            &[make_text_item("Dokumentation", &de_style)],
            &de_style,
            Pt(48.0),
            &mut fcx,
            &mut lcx,
        );
        assert!(
            de_lines.len() >= 2,
            "expected German 'Dokumentation' to hyphenate at 48pt, got {}",
            de_lines.len()
        );
        let de_first: String = de_lines[0].runs.iter().map(|r| r.text.as_str()).collect();
        assert!(de_first.ends_with('-'), "got {de_first:?}");

        // Direct unit check on `measure_hyphen_candidate` with multi-byte German word.
        let sample_run = &de_lines[0].runs[0];
        let adv = measure_hyphen_candidate(sample_run, "Do", 0, "Do-", 5.0);
        assert!(adv.is_finite() && adv > 5.0);
        // Synthetic '-' after multi-byte boundary in "üöäß" must NOT land mid-codepoint.
        let multibyte_lines = shape_inline_items(
            &[make_text_item("présentation", &fr_style)],
            &fr_style,
            Pt(46.0),
            &mut fcx,
            &mut lcx,
        );
        assert!(
            multibyte_lines.len() >= 2,
            "expected 'présentation' to wrap"
        );
        let mb_first: String = multibyte_lines[0]
            .runs
            .iter()
            .map(|r| r.text.as_str())
            .collect();
        assert!(mb_first.ends_with('-'), "got {mb_first:?}");
    }

    #[test]
    fn soft_hyphen_offsets_survive_leading_whitespace_collapse() {
        let (mut fcx, mut lcx) = test_contexts();
        let style = ComputedStyle {
            font_size: Pt(12.0),
            hyphens: Hyphens::Manual,
            ..ComputedStyle::default()
        };

        // Leading newline + indentation before an `&shy;` word must remap cleanly.
        let lines = shape_inline_items(
            &[make_text_item("\n   extra\u{00AD}ordinary\n", &style)],
            &style,
            Pt(50.0),
            &mut fcx,
            &mut lcx,
        );
        assert!(
            lines.len() >= 2,
            "expected indented '&shy;' word to break across >=2 lines, got {}",
            lines.len()
        );
        let first_text: String = lines[0].runs.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(
            first_text, "extra-",
            "expected exact break at &shy;, got {first_text:?}"
        );
        let second_text: String = lines[1].runs.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(second_text, "ordinary");

        // Multi-word with collapsed internal whitespace before soft-hyphenated word.
        let remapped =
            remap_soft_hyphen_offsets("  one\n   extraordinary", "one extraordinary", &[14]);
        assert_eq!(remapped, vec![9]);
    }

    #[test]
    fn hyphen_pull_up_respects_indent_and_alignment_without_overlap() {
        let (mut fcx, mut lcx) = test_contexts();
        for align in [TextAlign::Left, TextAlign::Right, TextAlign::Center] {
            let style = ComputedStyle {
                font_size: Pt(12.0),
                hyphens: Hyphens::Auto,
                lang: Some(Arc::from("en-US")),
                text_align: align,
                text_indent: TextIndent::Length(Pt(24.0)),
                ..ComputedStyle::default()
            };
            let wrap_w = Pt(110.0);
            let lines = shape_inline_items(
                &[make_text_item("Hi internationalization", &style)],
                &style,
                wrap_w,
                &mut fcx,
                &mut lcx,
            );
            assert!(lines.len() >= 2);
            for line in &lines {
                // Runs must be strictly non-overlapping left-to-right.
                for pair in line.runs.windows(2) {
                    let prev_end = pair[0].x_offset.raw() + pair[0].advance.raw();
                    assert!(
                        pair[1].x_offset.raw() + 0.05 >= prev_end,
                        "overlapping runs under {align:?}: {prev_end} > {}",
                        pair[1].x_offset.raw()
                    );
                }
                let right = line_right_edge(line);
                assert!(
                    right <= wrap_w.raw() + 1.0,
                    "line overflowed under {align:?}: {right} > {}",
                    wrap_w.raw()
                );
            }
        }
    }

    #[test]
    fn pseudo_styles_preserve_and_clear_cmyk_and_handle_leading_whitespace() {
        let (mut fcx, mut lcx) = test_contexts();
        let parent_cmyk = charta_css::CmykColor::new(0.0, 0.0, 0.0, 1.0);
        let fl_cmyk = charta_css::CmykColor::new(0.0, 1.0, 1.0, 0.0);

        let block = ComputedStyle {
            font_size: Pt(12.0),
            color: Color::BLACK,
            cmyk_color: Some(parent_cmyk),
            ..ComputedStyle::default()
        };
        let mut fl = block.clone();
        fl.font_size = Pt(24.0);
        fl.color = Color::rgba(255, 0, 0, 255);
        fl.cmyk_color = Some(fl_cmyk);

        let mut fline = block.clone();
        fline.color = Color::rgba(0, 0, 255, 255);
        // Explicitly override with sRGB (must clear parent `cmyk_color`).
        fline.cmyk_color = None;

        let items = [make_text_item(
            "\n   Typography matters across every single paginated line of a book.",
            &block,
        )];
        let entries = shape_inline_entries_with_pseudos(
            &items,
            &block,
            false,
            Pt(140.0),
            Some(&fl),
            Some(&fline),
            &mut fcx,
            &mut lcx,
        );
        assert!(entries.len() >= 2);
        let first_run = &entries[0].line.runs[0];
        assert_eq!(first_run.cmyk_color, Some(fl_cmyk));
        // Every remaining run on line 0 must carry `::first-line` color with cleared CMYK.
        let fline_runs: Vec<_> = entries[0]
            .line
            .runs
            .iter()
            .skip(1)
            .filter(|r| !r.text.trim().is_empty())
            .collect();
        assert_ne!(fline_runs, [] as [&ShapedGlyphRun; 0]);
        for run in fline_runs {
            assert_eq!(run.color, fline.color);
            assert_eq!(run.cmyk_color, None);
        }
        // Line 1 keeps parent CMYK untouched.
        assert!(
            entries[1]
                .line
                .runs
                .iter()
                .all(|r| r.cmyk_color == Some(parent_cmyk))
        );
    }

    #[test]
    fn inline_opacity_scales_cmyk_alpha() {
        let (mut fcx, mut lcx) = test_contexts();
        let style = ComputedStyle {
            font_size: Pt(12.0),
            color: Color::rgba(0, 0, 0, 255),
            cmyk_color: Some(charta_css::CmykColor::with_alpha(1.0, 0.0, 0.0, 0.0, 0.8)),
            ..ComputedStyle::default()
        };
        let item = InlineItem::Text {
            text: "CMYK".to_owned(),
            style: style.clone(),
            preserve_whitespace: false,
            decorations: ActiveDecorations::default(),
            inline_opacity: 0.5,
            link_href: None,
            struct_node: None,
            link_struct_node: None,
        };
        let lines = shape_inline_items(&[item], &style, Pt(200.0), &mut fcx, &mut lcx);
        let run = &lines[0].runs[0];
        let cmyk = run.cmyk_color.expect("expected cmyk_color on run");
        assert!(
            (cmyk.a - 0.4).abs() < 1e-4,
            "expected cmyk alpha 0.8 * 0.5 = 0.4, got {}",
            cmyk.a
        );
        assert_eq!(run.color.a, 128);
    }
}
