//! Pure-Rust PDF backend for Charta powered by `krilla`.
//!
//! Embeds subsetted OpenType/TrueType fonts with Unicode `/ToUnicode` mappings,
//! renders shaped glyph runs, vector rectangles, and CSS borders into
//! deterministic PDF documents.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::{Arc, OnceLock};

use charta_css::{BorderStyle, Color, CornerRadii};
use charta_layout::{
    BookmarkItem, FontRef, ImageSource, LinkTarget, NamedAnchor, Rect, ShapedGlyph,
};
use charta_paint::{DrawCommand, PageDisplayList};
use krilla::action::LinkAction;
use krilla::annotation::{Annotation, LinkAnnotation as KrillaLinkAnnotation, Target};
use krilla::color::rgb;
use krilla::destination::{NamedDestination, XyzDestination};
use krilla::geom::{Path, PathBuilder, Point, Rect as KrillaRect, Size as KrillaSize, Transform};
use krilla::image::Image as KrillaImage;
use krilla::metadata::Metadata;
use krilla::num::NormalizedF32;
use krilla::outline::{Outline, OutlineNode};
use krilla::page::PageSettings;
use krilla::paint::{Fill, FillRule, LineCap, LineJoin, Stroke, StrokeDash};
use krilla::surface::Location;
use krilla::text::{Font, Glyph, GlyphId, Tag};
use krilla::{Data, Document, SerializeSettings};
use krilla_svg::{SurfaceExt, SvgSettings};
use thiserror::Error;

/// Document-level PDF metadata, bookmarks (outline), and named anchor destinations.
#[derive(Debug, Clone, Default)]
pub struct PdfDocumentMetadata {
    pub title: Option<String>,
    pub bookmarks: Vec<BookmarkItem>,
    pub anchors: Vec<NamedAnchor>,
    /// Extra in-memory SFNT font binaries (from `Engine::register_font` or `@font-face`)
    /// made available to inline `<svg><text>` rendering.
    pub svg_fonts: Vec<Arc<[u8]>>,
    /// When `true`, inline `<svg>` rendering will not load OS system fonts into `usvg::fontdb`.
    pub svg_disable_system_fonts: bool,
}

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
    emit_pdf_with_metadata(pages, &PdfDocumentMetadata::default())
}

/// Serializes per-page display lists along with PDF bookmarks, named destinations,
/// and document metadata into a deterministic PDF byte buffer using `krilla`.
///
/// # Errors
/// Returns [`PdfError`] if `pages` is empty, a page has non-positive dimensions,
/// a font cannot be parsed, or `krilla` serialization fails.
#[allow(clippy::too_many_lines)]
pub fn emit_pdf_with_metadata(
    pages: &[PageDisplayList],
    metadata: &PdfDocumentMetadata,
) -> Result<Vec<u8>, PdfError> {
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
    if let Some(title) = &metadata.title
        && !title.is_empty()
    {
        document.set_metadata(
            Metadata::new()
                .title(title.clone())
                .producer(String::from("Charta")),
        );
    }

    let mut font_cache: HashMap<FontCacheKey, Font> = HashMap::new();
    let mut blob_hashes: HashMap<u64, u64> = HashMap::new();
    let mut static_font_cache: HashMap<(u64, u32), Font> = HashMap::new();
    let mut custom_svg_fontdb: Option<Arc<usvg::fontdb::Database>> = None;
    let page_count = pages.len();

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
                    let font = resolve_krilla_font(
                        &run.font,
                        &mut blob_hashes,
                        &mut static_font_cache,
                        &mut font_cache,
                    )?;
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
                            let fontdb = resolve_svg_fontdb(metadata, &mut custom_svg_fontdb);
                            let opts = usvg::Options {
                                fontdb,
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

        // Emit clickable link annotations on this page.
        for link in &page_dl.links {
            let Some(krect) = KrillaRect::from_xywh(
                link.rect.x.raw(),
                link.rect.y.raw(),
                link.rect.width.raw(),
                link.rect.height.raw(),
            ) else {
                continue;
            };
            let target = match &link.target {
                LinkTarget::Uri(uri) => Target::Action(LinkAction::new(uri.clone()).into()),
                LinkTarget::Internal {
                    page_index, x, y, ..
                } => {
                    if *page_index >= page_count {
                        continue;
                    }
                    Target::Destination(
                        XyzDestination::new(*page_index, Point::from_xy(x.raw(), y.raw())).into(),
                    )
                }
            };
            let annot = Annotation::new_link(
                KrillaLinkAnnotation::new(krect, target),
                link.alt_text.clone(),
            );
            page.add_annotation(annot);
        }

        page.finish();
    }

    // Register unique PDF Named Destinations for HTML element `id="..."` anchors.
    let mut seen_anchors = HashSet::new();
    for anchor in &metadata.anchors {
        if anchor.page_index < page_count && seen_anchors.insert(anchor.name.as_str()) {
            let dest = NamedDestination::new(
                anchor.name.clone(),
                XyzDestination::new(
                    anchor.page_index,
                    Point::from_xy(anchor.x.raw(), anchor.y.raw()),
                ),
            );
            let _ = document.register_named_destination(dest);
        }
    }

    // Build hierarchical PDF outline (bookmarks) from document-order heading levels.
    if let Some(outline) = build_pdf_outline(&metadata.bookmarks, page_count) {
        document.set_outline(outline);
    }

    document
        .finish()
        .map_err(|err| PdfError::Serialization(format!("{err:?}")))
}

fn build_pdf_outline(bookmarks: &[BookmarkItem], page_count: usize) -> Option<Outline> {
    let mut outline = Outline::new();
    let mut stack: Vec<(u8, OutlineNode)> = Vec::new();
    let mut count = 0_usize;

    for bm in bookmarks {
        if bm.page_index >= page_count || bm.title.is_empty() {
            continue;
        }
        let dest = XyzDestination::new(bm.page_index, Point::from_xy(bm.x.raw(), bm.y.raw()));
        let node = OutlineNode::new(bm.title.clone(), dest).with_open(bm.open);

        while let Some(&(top_level, _)) = stack.last() {
            if top_level >= bm.level {
                let (_, finished) = stack.pop().expect("non-empty stack");
                if let Some((_, parent)) = stack.last_mut() {
                    parent.push_child(finished);
                } else {
                    outline.push_child(finished);
                }
            } else {
                break;
            }
        }

        stack.push((bm.level, node));
        count += 1;
    }

    while let Some((_, finished)) = stack.pop() {
        if let Some((_, parent)) = stack.last_mut() {
            parent.push_child(finished);
        } else {
            outline.push_child(finished);
        }
    }

    if count > 0 { Some(outline) } else { None }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for chunk in bytes.chunks(8) {
        let mut word = 0_u64;
        for (i, &b) in chunk.iter().enumerate() {
            word |= u64::from(b) << (i * 8);
        }
        hash ^= word;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash ^= bytes.len() as u64;
    hash.wrapping_mul(0x0100_0000_01b3)
}

fn resolve_krilla_font(
    font_ref: &FontRef,
    blob_hashes: &mut HashMap<u64, u64>,
    static_cache: &mut HashMap<(u64, u32), Font>,
    cache: &mut HashMap<FontCacheKey, Font>,
) -> Result<Font, PdfError> {
    // Fast path for non-variable fonts (avoids allocating `Vec` for cache key on every glyph run).
    if font_ref.variations.is_empty()
        && let Some(existing) = static_cache.get(&(font_ref.id, font_ref.index))
    {
        return Ok(existing.clone());
    }

    // Deduplicate identical font files loaded across independent worker FontContexts by content hash.
    let content_hash = *blob_hashes
        .entry(font_ref.id)
        .or_insert_with(|| fnv1a_64(font_ref.data.as_ref().as_ref()));

    let key: FontCacheKey = (
        content_hash,
        font_ref.index,
        font_ref
            .variations
            .iter()
            .map(|(tag, val)| (*tag, val.to_bits()))
            .collect(),
    );

    if let Some(existing) = cache.get(&key) {
        if font_ref.variations.is_empty() {
            static_cache.insert((font_ref.id, font_ref.index), existing.clone());
        }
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

    if font_ref.variations.is_empty() {
        static_cache.insert((font_ref.id, font_ref.index), font.clone());
    }
    cache.insert(key, font.clone());
    Ok(font)
}

fn shared_svg_fontdb() -> &'static Arc<usvg::fontdb::Database> {
    static FONTDB: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    FONTDB.get_or_init(|| {
        #[cfg(all(feature = "system-fonts", not(target_arch = "wasm32")))]
        let db = {
            let mut db = usvg::fontdb::Database::new();
            db.load_system_fonts();
            db
        };
        #[cfg(not(all(feature = "system-fonts", not(target_arch = "wasm32"))))]
        let db = usvg::fontdb::Database::new();
        Arc::new(db)
    })
}

fn resolve_svg_fontdb(
    metadata: &PdfDocumentMetadata,
    cache: &mut Option<Arc<usvg::fontdb::Database>>,
) -> Arc<usvg::fontdb::Database> {
    if metadata.svg_fonts.is_empty() && !metadata.svg_disable_system_fonts {
        return Arc::clone(shared_svg_fontdb());
    }
    Arc::clone(cache.get_or_insert_with(|| {
        let mut db = usvg::fontdb::Database::new();
        #[cfg(all(feature = "system-fonts", not(target_arch = "wasm32")))]
        if !metadata.svg_disable_system_fonts {
            db.load_system_fonts();
        }
        let mut first_family: Option<String> = None;
        for blob in &metadata.svg_fonts {
            let ids = db.load_font_source(usvg::fontdb::Source::Binary(Arc::new(blob.to_vec())));
            if first_family.is_none()
                && let Some(face) = ids.first().and_then(|id| db.face(*id))
                && let Some((name, _)) = face.families.first()
            {
                first_family = Some(name.clone());
            }
        }
        if let Some(fam) = first_family {
            if metadata.svg_disable_system_fonts
                || !cfg!(all(feature = "system-fonts", not(target_arch = "wasm32")))
            {
                db.set_sans_serif_family(fam.clone());
                db.set_serif_family(fam.clone());
                db.set_monospace_family(fam);
            }
        }
        Arc::new(db)
    }))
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
            links: Vec::new(),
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

    #[test]
    fn emits_links_named_destinations_and_hierarchical_outlines() {
        use charta_layout::LinkAnnotation;

        let p1 = PageDisplayList {
            page_number: 1,
            size: PageSize::A4,
            commands: Vec::new(),
            links: vec![
                LinkAnnotation {
                    rect: Rect {
                        x: Pt(40.0),
                        y: Pt(80.0),
                        width: Pt(120.0),
                        height: Pt(14.0),
                    },
                    target: LinkTarget::Uri(String::from("https://charta.dev")),
                    alt_text: Some(String::from("Charta Website")),
                },
                LinkAnnotation {
                    rect: Rect {
                        x: Pt(40.0),
                        y: Pt(100.0),
                        width: Pt(100.0),
                        height: Pt(14.0),
                    },
                    target: LinkTarget::Internal {
                        page_index: 1,
                        x: Pt(40.0),
                        y: Pt(60.0),
                        anchor: Some(String::from("chapter-2")),
                    },
                    alt_text: None,
                },
            ],
        };
        let p2 = PageDisplayList {
            page_number: 2,
            size: PageSize::A4.landscape(),
            commands: Vec::new(),
            links: Vec::new(),
        };

        let meta = PdfDocumentMetadata {
            title: Some(String::from("Charta Paged Media")),
            bookmarks: vec![
                BookmarkItem {
                    title: String::from("Chapter 1"),
                    level: 1,
                    page_index: 0,
                    x: Pt(40.0),
                    y: Pt(40.0),
                    open: true,
                },
                BookmarkItem {
                    title: String::from("Section 1.1"),
                    level: 2,
                    page_index: 0,
                    x: Pt(40.0),
                    y: Pt(120.0),
                    open: true,
                },
                BookmarkItem {
                    title: String::from("Chapter 2"),
                    level: 1,
                    page_index: 1,
                    x: Pt(40.0),
                    y: Pt(60.0),
                    open: false,
                },
            ],
            anchors: vec![NamedAnchor {
                name: String::from("chapter-2"),
                page_index: 1,
                x: Pt(40.0),
                y: Pt(60.0),
            }],
            ..PdfDocumentMetadata::default()
        };

        let pages = [p1, p2];
        let pdf1 = emit_pdf_with_metadata(&pages, &meta).unwrap();
        let pdf2 = emit_pdf_with_metadata(&pages, &meta).unwrap();
        assert_eq!(pdf1, pdf2, "annotated PDF must be byte-for-byte deterministic");

        let lossy = String::from_utf8_lossy(&pdf1);
        assert!(lossy.contains("/Subtype /Link") || lossy.contains("/Subtype/Link"));
        assert!(lossy.contains("https://charta.dev"));
        assert!(lossy.contains("/Outlines"));
        assert!(lossy.contains("/Title (Charta Paged Media)") || lossy.contains("/Title(Charta Paged Media)"));
        assert!(lossy.contains("chapter-2"));
    }
}
