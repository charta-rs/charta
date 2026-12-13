//! Pure-Rust PDF backend for Charta powered by `krilla`.
//!
//! Embeds subsetted OpenType/TrueType fonts with Unicode `/ToUnicode` mappings,
//! renders shaped glyph runs, vector rectangles, and CSS borders into
//! deterministic PDF documents.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, OnceLock};

use charta_css::{BorderStyle, Color, CornerRadii};
use charta_layout::{FontRef, ImageSource, Rect, ShapedGlyph};
use charta_paint::{DrawCommand, PageDisplayList};
use krilla::color::rgb;
use krilla::geom::{Path, PathBuilder, Point, Rect as KrillaRect, Size as KrillaSize, Transform};
use krilla::image::Image as KrillaImage;
use krilla::num::NormalizedF32;
use krilla::page::PageSettings;
use krilla::paint::{Fill, FillRule, LineCap, LineJoin, Stroke, StrokeDash};
use krilla::surface::Location;
use krilla::text::{Font, Glyph, GlyphId, Tag};
use krilla::{Data, Document, SerializeSettings};
use krilla_svg::{SurfaceExt, SvgSettings};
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
#[allow(clippy::too_many_lines)]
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
                DrawCommand::FillRoundedRect { rect, radii, color } => {
                    if color.a == 0 {
                        continue;
                    }
                    if let Some(path) = build_rounded_rect_path(*rect, *radii) {
                        surface.set_fill(Some(make_fill(*color)));
                        surface.set_stroke(None);
                        surface.draw_path(&path);
                    }
                }
                DrawCommand::StrokeRoundedRect {
                    rect,
                    radii,
                    width,
                    style,
                    color,
                } => {
                    if color.a == 0
                        || width.raw() <= 0.0
                        || matches!(*style, BorderStyle::None | BorderStyle::Hidden)
                    {
                        continue;
                    }
                    if let Some(path) = build_rounded_rect_path(*rect, *radii) {
                        surface.set_fill(None);
                        surface.set_stroke(Some(make_stroke(*color, width.raw(), *style)));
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
                DrawCommand::DrawImage {
                    rect,
                    clip_rect,
                    source,
                } => {
                    let Some(size) = KrillaSize::from_wh(rect.width.raw(), rect.height.raw()) else {
                        continue;
                    };

                    let mut pushed_clip = false;
                    if let Some(clip) = clip_rect
                        && let Some(kclip) = KrillaRect::from_xywh(
                            clip.x.raw(),
                            clip.y.raw(),
                            clip.width.raw(),
                            clip.height.raw(),
                        )
                    {
                        let mut pb = PathBuilder::new();
                        pb.push_rect(kclip);
                        if let Some(clip_path) = pb.finish() {
                            surface.push_clip_path(&clip_path, &FillRule::NonZero);
                            pushed_clip = true;
                        }
                    }

                    let translate = Transform::from_translate(rect.x.raw(), rect.y.raw());
                    surface.push_transform(&translate);

                    match source {
                        ImageSource::Png(bytes) => {
                            if let Ok(image) =
                                KrillaImage::from_png(Data::from(Arc::clone(bytes)), true)
                            {
                                surface.draw_image(image, size);
                            }
                        }
                        ImageSource::Jpeg(bytes) => {
                            if let Ok(image) =
                                KrillaImage::from_jpeg(Data::from(Arc::clone(bytes)), true)
                            {
                                surface.draw_image(image, size);
                            }
                        }
                        ImageSource::Svg(bytes) => {
                            let opts = usvg::Options {
                                fontdb: Arc::clone(shared_svg_fontdb()),
                                ..usvg::Options::default()
                            };
                            if let Ok(tree) = usvg::Tree::from_data(bytes, &opts) {
                                let _ = surface.draw_svg(&tree, size, SvgSettings::default());
                            }
                        }
                    }

                    surface.pop();
                    if pushed_clip {
                        surface.pop();
                    }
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

fn shared_svg_fontdb() -> &'static Arc<usvg::fontdb::Database> {
    static FONTDB: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    FONTDB.get_or_init(|| {
        let mut db = usvg::fontdb::Database::new();
        db.load_system_fonts();
        Arc::new(db)
    })
}

/// Builds a CSS rounded-rectangle path using cubic Bezier quarter-circle arcs,
/// clamping corner radii per CSS Backgrounds & Borders Level 3 §5.5.
fn build_rounded_rect_path(rect: Rect, radii: CornerRadii) -> Option<Path> {
    const KAPPA: f32 = 0.552_284_8;

    let x = rect.x.raw();
    let y = rect.y.raw();
    let w = rect.width.raw();
    let h = rect.height.raw();
    if w <= 0.0 || h <= 0.0 {
        return None;
    }

    let mut tl = radii.top_left.raw().max(0.0);
    let mut tr = radii.top_right.raw().max(0.0);
    let mut br = radii.bottom_right.raw().max(0.0);
    let mut bl = radii.bottom_left.raw().max(0.0);

    // Scale down proportionally if adjacent corner radii exceed box dimensions.
    let mut scale = 1.0_f32;
    if tl + tr > w && (tl + tr) > 0.0 {
        scale = scale.min(w / (tl + tr));
    }
    if bl + br > w && (bl + br) > 0.0 {
        scale = scale.min(w / (bl + br));
    }
    if tl + bl > h && (tl + bl) > 0.0 {
        scale = scale.min(h / (tl + bl));
    }
    if tr + br > h && (tr + br) > 0.0 {
        scale = scale.min(h / (tr + br));
    }
    tl *= scale;
    tr *= scale;
    br *= scale;
    bl *= scale;

    let mut pb = PathBuilder::new();
    pb.move_to(x + tl, y);
    pb.line_to(x + w - tr, y);
    if tr > 0.0 {
        let ctrl = tr * KAPPA;
        pb.cubic_to(x + w - tr + ctrl, y, x + w, y + tr - ctrl, x + w, y + tr);
    }
    pb.line_to(x + w, y + h - br);
    if br > 0.0 {
        let ctrl = br * KAPPA;
        pb.cubic_to(
            x + w,
            y + h - br + ctrl,
            x + w - br + ctrl,
            y + h,
            x + w - br,
            y + h,
        );
    }
    pb.line_to(x + bl, y + h);
    if bl > 0.0 {
        let ctrl = bl * KAPPA;
        pb.cubic_to(x + bl - ctrl, y + h, x, y + h - bl + ctrl, x, y + h - bl);
    }
    pb.line_to(x, y + tl);
    if tl > 0.0 {
        let ctrl = tl * KAPPA;
        pb.cubic_to(x, y + tl - ctrl, x + tl - ctrl, y, x + tl, y);
    }
    pb.close();
    pb.finish()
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
                DrawCommand::FillRoundedRect {
                    rect: Rect {
                        x: Pt(36.0),
                        y: Pt(110.0),
                        width: Pt(120.0),
                        height: Pt(32.0),
                    },
                    radii: CornerRadii::uniform(Pt(6.0)),
                    color: Color::rgb(241, 245, 249),
                },
                DrawCommand::StrokeRoundedRect {
                    rect: Rect {
                        x: Pt(36.5),
                        y: Pt(110.5),
                        width: Pt(119.0),
                        height: Pt(31.0),
                    },
                    radii: CornerRadii::uniform(Pt(5.5)),
                    width: Pt(1.0),
                    style: BorderStyle::Solid,
                    color: Color::rgb(148, 163, 184),
                },
                DrawCommand::DrawImage {
                    rect: Rect {
                        x: Pt(36.0),
                        y: Pt(160.0),
                        width: Pt(120.0),
                        height: Pt(60.0),
                    },
                    clip_rect: None,
                    source: ImageSource::Svg(Arc::new(
                        br##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="60" viewBox="0 0 120 60"><rect x="4" y="4" width="112" height="52" rx="6" fill="#2563eb"/></svg>"##.to_vec(),
                    )),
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
