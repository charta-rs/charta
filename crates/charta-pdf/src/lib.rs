//! Pure-Rust PDF backend for Charta powered by `krilla`.
//!
//! Embeds subsetted OpenType/TrueType fonts with Unicode `/ToUnicode` mappings,
//! renders shaped glyph runs, vector rectangles, and CSS borders into
//! deterministic PDF documents.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use charta_css::{BorderStyle, Color};
use charta_layout::{FontRef, ShapedGlyph};
use charta_paint::{DrawCommand, PageDisplayList};
use krilla::color::rgb;
use krilla::geom::{PathBuilder, Point, Rect as KrillaRect};
use krilla::num::NormalizedF32;
use krilla::page::PageSettings;
use krilla::paint::{Fill, FillRule, LineCap, LineJoin, Stroke, StrokeDash};
use krilla::surface::Location;
use krilla::text::{Font, Glyph, GlyphId, Tag};
use krilla::{Data, Document, SerializeSettings};
use thiserror::Error;

/// Errors emitted while serializing PDF bytes.
#[derive(Debug, Error)]
pub enum PdfError {
    #[error("cannot emit a PDF with zero pages")]
    EmptyDocument,
    #[error("invalid page dimensions on page {page_number}: {width}x{height}pt")]
    InvalidPageDimensions {
        page_number: usize,
        width: f32,
        height: f32,
    },
    #[error("failed to load embedded font (id={font_id}, index={index})")]
    FontLoadFailed { font_id: u64, index: u32 },
    #[error("PDF serialization failed: {0}")]
    Serialization(String),
}

type FontCacheKey = (u64, u32, Vec<([u8; 4], u32)>);

/// Adapter bridging Charta's layout-space [`ShapedGlyph`] (PDF points, Y-down)
/// to `krilla`'s normalized [`Glyph`] trait (em-relative, Y-up).
struct PdfGlyph<'a> {
    glyph: &'a ShapedGlyph,
    inv_font_size: f32,
}

impl Glyph for PdfGlyph<'_> {
    fn glyph_id(&self) -> GlyphId {
        GlyphId::new(self.glyph.glyph_id)
    }

    fn text_range(&self) -> Range<usize> {
        self.glyph.text_range.clone()
    }

    fn x_advance(&self, size: f32) -> f32 {
        (self.glyph.x_advance * self.inv_font_size) * size
    }

    fn x_offset(&self, size: f32) -> f32 {
        (self.glyph.x_offset * self.inv_font_size) * size
    }

    fn y_offset(&self, size: f32) -> f32 {
        (-self.glyph.y_offset * self.inv_font_size) * size
    }

    fn y_advance(&self, _size: f32) -> f32 {
        0.0
    }

    fn location(&self) -> Option<Location> {
        None
    }
}

/// Serializes per-page display lists into a deterministic PDF byte buffer using `krilla`.
///
/// # Errors
/// Returns [`PdfError`] if `pages` is empty, a page has non-positive dimensions,
/// a font cannot be parsed, or `krilla` serialization fails.
pub fn emit_pdf(pages: &[PageDisplayList]) -> Result<Vec<u8>, PdfError> {
    if pages.is_empty() {
        return Err(PdfError::EmptyDocument);
    }

    let settings = SerializeSettings {
        compress_content_streams: true,
        xmp_metadata: false,
        enable_tagging: false,
        ..SerializeSettings::default()
    };

    let mut document = Document::new_with(settings);
    let mut font_cache: HashMap<FontCacheKey, Font> = HashMap::new();

    for page_dl in pages {
        let w = page_dl.size.width.raw();
        let h = page_dl.size.height.raw();
        let page_settings =
            PageSettings::from_wh(w, h).ok_or(PdfError::InvalidPageDimensions {
                page_number: page_dl.page_number,
                width: w,
                height: h,
            })?;

        let mut page = document.start_page_with(page_settings);
        let mut surface = page.surface();

        for cmd in &page_dl.commands {
            match cmd {
                DrawCommand::FillRect { rect, color } => {
                    if color.a == 0 {
                        continue;
                    }
                    let Some(krect) = KrillaRect::from_xywh(
                        rect.x.raw(),
                        rect.y.raw(),
                        rect.width.raw(),
                        rect.height.raw(),
                    ) else {
                        continue;
                    };
                    let mut pb = PathBuilder::new();
                    pb.push_rect(krect);
                    if let Some(path) = pb.finish() {
                        surface.set_fill(Some(make_fill(*color)));
                        surface.set_stroke(None);
                        surface.draw_path(&path);
                    }
                }
                DrawCommand::StrokeLine {
                    x1,
                    y1,
                    x2,
                    y2,
                    width,
                    style,
                    color,
                } => {
                    if color.a == 0 || width.raw() <= 0.0 || matches!(*style, BorderStyle::None | BorderStyle::Hidden) {
                        continue;
                    }
                    let mut pb = PathBuilder::new();
                    pb.move_to(x1.raw(), y1.raw());
                    pb.line_to(x2.raw(), y2.raw());
                    if let Some(path) = pb.finish() {
                        surface.set_fill(None);
                        surface.set_stroke(Some(make_stroke(*color, width.raw(), *style)));
                        surface.draw_path(&path);
                    }
                }
                DrawCommand::DrawGlyphRun { x, y, run } => {
                    if run.color.a == 0 || run.glyphs.is_empty() || run.font_size.raw() <= 0.0 {
                        continue;
                    }
                    let font = resolve_krilla_font(&run.font, &mut font_cache)?;
                    let font_size = run.font_size.raw();
                    let inv_font_size = 1.0 / font_size;
                    let glyphs: Vec<PdfGlyph<'_>> = run
                        .glyphs
                        .iter()
                        .map(|g| PdfGlyph {
                            glyph: g,
                            inv_font_size,
                        })
                        .collect();

                    surface.set_fill(Some(make_fill(run.color)));
                    surface.set_stroke(None);
                    surface.draw_glyphs(
                        Point::from_xy(x.raw(), y.raw()),
                        &glyphs,
                        font,
                        &run.text,
                        font_size,
                        false,
                    );
                }
            }
        }

        surface.finish();
        page.finish();
    }

    document
        .finish()
        .map_err(|err| PdfError::Serialization(format!("{err:?}")))
}

fn resolve_krilla_font(
    font_ref: &FontRef,
    cache: &mut HashMap<FontCacheKey, Font>,
) -> Result<Font, PdfError> {
    let key: FontCacheKey = (
        font_ref.id,
        font_ref.index,
        font_ref
            .variations
            .iter()
            .map(|(tag, val)| (*tag, val.to_bits()))
            .collect(),
    );

    if let Some(existing) = cache.get(&key) {
        return Ok(existing.clone());
    }

    let data = Data::from(Arc::clone(&font_ref.data));
    let vars: Vec<(Tag, f32)> = font_ref
        .variations
        .iter()
        .map(|(tag, val)| (Tag::new(tag), *val))
        .collect();

    let font = Font::new_variable(data, font_ref.index, &vars).ok_or(PdfError::FontLoadFailed {
        font_id: font_ref.id,
        index: font_ref.index,
    })?;

    cache.insert(key, font.clone());
    Ok(font)
}

fn make_fill(color: Color) -> Fill {
    Fill {
        paint: rgb::Color::new(color.r, color.g, color.b).into(),
        opacity: NormalizedF32::new(f32::from(color.a) / 255.0).unwrap_or(NormalizedF32::ONE),
        rule: FillRule::NonZero,
    }
}

fn make_stroke(color: Color, width: f32, style: BorderStyle) -> Stroke {
    let (line_cap, dash) = match style {
        BorderStyle::Dashed => (
            LineCap::Butt,
            Some(StrokeDash {
                array: vec![(width * 3.0).max(2.0), (width * 2.0).max(1.5)],
                offset: 0.0,
            }),
        ),
        BorderStyle::Dotted => (
            LineCap::Round,
            Some(StrokeDash {
                array: vec![0.01, (width * 2.0).max(1.5)],
                offset: 0.0,
            }),
        ),
        BorderStyle::None | BorderStyle::Hidden | BorderStyle::Solid | BorderStyle::Double => {
            (LineCap::Butt, None)
        }
    };

    Stroke {
        paint: rgb::Color::new(color.r, color.g, color.b).into(),
        width,
        miter_limit: 4.0,
        line_cap,
        line_join: LineJoin::Miter,
        opacity: NormalizedF32::new(f32::from(color.a) / 255.0).unwrap_or(NormalizedF32::ONE),
        dash,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use charta_css::{Color, PageSize, Pt};
    use charta_layout::Rect;

    #[test]
    fn emits_valid_deterministic_pdf_with_krilla() {
        let page = PageDisplayList {
            page_number: 1,
            size: PageSize::A4,
            commands: vec![
                DrawCommand::FillRect {
                    rect: Rect {
                        x: Pt(36.0),
                        y: Pt(36.0),
                        width: Pt(200.0),
                        height: Pt(40.0),
                    },
                    color: Color::rgb(37, 99, 235),
                },
                DrawCommand::StrokeLine {
                    x1: Pt(36.0),
                    y1: Pt(90.0),
                    x2: Pt(236.0),
                    y2: Pt(90.0),
                    width: Pt(1.5),
                    style: BorderStyle::Dashed,
                    color: Color::BLACK,
                },
            ],
        };

        let first = emit_pdf(std::slice::from_ref(&page)).unwrap();
        let second = emit_pdf(&[page]).unwrap();

        assert!(first.starts_with(b"%PDF-1."));
        assert!(first.ends_with(b"%%EOF") || first.ends_with(b"%%EOF\n"));
        assert_eq!(first, second, "PDF output must be byte-for-byte deterministic");
    }

    #[test]
    fn rejects_empty_document() {
        assert!(matches!(emit_pdf(&[]), Err(PdfError::EmptyDocument)));
    }
}
