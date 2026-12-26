//! Fragmentation-first layout & pagination engine for Charta.
//!
//! Rather than laying out an infinite vertical viewport and slicing afterward,
//! `charta-layout` shapes text via `parley` + `fontique` and flows boxes
//! directly into bounded [`PageFragment`]s, honoring the CSS box model,
//! `break-before`, `break-after`, `break-inside: avoid`, `orphans`, `widows`,
//! and explicit page budgets.

pub mod accessibility;
mod block;
mod book;
mod floats;
mod fonts;
pub mod forms;
pub mod hyphenation;
mod inline;
mod media;
pub mod multicol;
mod paged;
mod positioned;
mod resources;
mod table;
mod taffy_layout;

#[cfg(feature = "parallel")]
use std::cell::RefCell;
use std::fmt;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use charta_css::{
    BackgroundPosition, BackgroundRepeat, BackgroundSize, BorderCmykColors, BorderSide, Borders,
    BoxShadow, ClipPath, CmykColor, Color, CornerRadii, GradientDirection, GradientStop,
    MixBlendMode, PageMarks, PageSize, PageStyle, Pt, RadialShape, RadialSize, StyleTree,
    TextDecorationStyle, TextShadow,
};
use charta_dom::Document;
use parley::fontique::{
    Blob, Collection, CollectionOptions, FallbackKey, FamilyId, GenericFamily, Script, SourceCache,
};
use thiserror::Error;

use crate::fonts::OwnedFontOverride;
use crate::resources::AssetContext;
pub use accessibility::{
    ArtifactKind, DocumentMetadata, FragmentTag, ListNumbering, StructNode, StructNodeId,
    StructRole, StructTree, TableHeaderScope, TextDirection, extract_document_metadata,
};
pub use media::ImageSource;
pub use resources::{MemoryResourceLoader, ResourceKind, ResourceLoader};

/// Default maximum DOM nesting depth accepted by layout before returning
/// [`LayoutError::NestingDepthExceeded`].
pub const DEFAULT_MAX_NESTING_DEPTH: usize = 64;

/// Errors raised during layout or pagination.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum LayoutError {
    #[error("page budget exceeded (limit: {limit})")]
    PageBudgetExceeded { limit: usize },
    #[error("DOM nesting depth exceeded (limit: {limit})")]
    NestingDepthExceeded { limit: usize },
}

static CUSTOM_FONT_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Generic CSS font families populated as fallbacks when a font database has no OS system fonts.
const FALLBACK_GENERIC_FAMILIES: [GenericFamily; 9] = [
    GenericFamily::SansSerif,
    GenericFamily::Serif,
    GenericFamily::Monospace,
    GenericFamily::SystemUi,
    GenericFamily::UiSansSerif,
    GenericFamily::UiSerif,
    GenericFamily::UiMonospace,
    GenericFamily::Cursive,
    GenericFamily::Fantasy,
];

/// Common Unicode scripts pre-seeded with `locale = None` in `fontique`'s fallback map.
///
/// In `fontique 0.14`, querying a `(script, Some(locale))` pair whose locale is not
/// specially tracked (for example `("Latn", Some("en"))` from `<html lang="en">`) produces
/// an untracked `FallbackKey` that bypasses `FallbackMap::set`, causing every shaped block
/// to invoke OS font fallback (e.g., Fontconfig `FcFontMatch`) repeatedly. Seeding the
/// default (`locale = None`) entry once per `Collection` makes all subsequent lookups hit
/// the in-memory `FallbackMap` in O(1) with identical fallback results.
const PREWARM_FALLBACK_SCRIPTS: [[u8; 4]; 10] = [
    *b"Latn", *b"Zyyy", *b"Zinh", *b"Hani", *b"Cyrl", *b"Grek", *b"Arab", *b"Hebr", *b"Deva",
    *b"Thai",
];

fn make_parley_font_context(use_system_fonts: bool) -> parley::FontContext {
    let system_fonts = use_system_fonts && cfg!(feature = "system-fonts");
    let options = CollectionOptions {
        shared: false,
        system_fonts,
    };
    let mut collection = Collection::new(options);
    if system_fonts {
        for tag in PREWARM_FALLBACK_SCRIPTS {
            let _ = collection.fallback_families(FallbackKey::new(Script::from_bytes(tag), None));
        }
    }
    parley::FontContext {
        collection,
        source_cache: SourceCache::default(),
    }
}

fn populate_empty_generic_families(collection: &mut Collection, registered: &[FamilyId]) {
    if registered.is_empty() {
        return;
    }
    for generic in FALLBACK_GENERIC_FAMILIES {
        if collection.generic_families(generic).next().is_none() {
            collection.set_generic_families(generic, registered.iter().copied());
        }
    }
}

/// Custom font snapshot shared with Rayon worker threads so each worker can maintain
/// its own lock-free, uncontended `parley::FontContext` + `LayoutContext`.
#[derive(Default, Clone)]
pub(crate) struct WorkerFontSync {
    #[cfg(feature = "parallel")]
    epoch: u64,
    #[cfg(feature = "parallel")]
    use_system_fonts: bool,
    #[cfg(feature = "parallel")]
    custom_fonts: Arc<Vec<(Blob<u8>, Option<OwnedFontOverride>)>>,
}

#[cfg(feature = "parallel")]
impl WorkerFontSync {
    pub(crate) fn with_contexts<R>(
        &self,
        f: impl FnOnce(&mut parley::FontContext, &mut parley::LayoutContext<inline::TextBrush>) -> R,
    ) -> R {
        struct LocalWorker {
            font_cx: parley::FontContext,
            layout_cx: parley::LayoutContext<inline::TextBrush>,
            synced_epoch: u64,
            use_system_fonts: bool,
        }

        thread_local! {
            static WORKER: RefCell<Option<LocalWorker>> = const { RefCell::new(None) };
        }

        WORKER.with(|cell| {
            let mut slot = cell.borrow_mut();
            let needs_init = match slot.as_ref() {
                None => true,
                Some(w) => {
                    w.synced_epoch != self.epoch || w.use_system_fonts != self.use_system_fonts
                }
            };
            if needs_init {
                let mut font_cx = make_parley_font_context(self.use_system_fonts);
                for (blob, info_override) in self.custom_fonts.iter() {
                    let ov = info_override.as_ref().map(OwnedFontOverride::as_fontique);
                    let registered = font_cx.collection.register_fonts(blob.clone(), ov);
                    let family_ids: Vec<FamilyId> =
                        registered.into_iter().map(|(id, _)| id).collect();
                    populate_empty_generic_families(&mut font_cx.collection, &family_ids);
                }
                *slot = Some(LocalWorker {
                    font_cx,
                    layout_cx: parley::LayoutContext::new(),
                    synced_epoch: self.epoch,
                    use_system_fonts: self.use_system_fonts,
                });
            }
            let worker = slot.as_mut().expect("worker initialized");
            f(&mut worker.font_cx, &mut worker.layout_cx)
        })
    }
}

/// Reusable font database backed by `fontique` (system fonts + optional in-memory fonts).
///
/// Construct once per [`charta::Engine`] and reuse across documents to avoid
/// repeated system font discovery.
#[derive(Clone)]
pub struct FontContext {
    inner: parley::FontContext,
    custom_fonts: Arc<Vec<(Blob<u8>, Option<OwnedFontOverride>)>>,
    custom_epoch: u64,
    use_system_fonts: bool,
}

impl Default for FontContext {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for FontContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FontContext")
            .field("use_system_fonts", &self.use_system_fonts)
            .field("custom_fonts", &self.custom_fonts.len())
            .finish_non_exhaustive()
    }
}

impl FontContext {
    /// Creates a new [`FontContext`], discovering installed system fonts when the
    /// `system-fonts` Cargo feature is enabled.
    #[must_use]
    pub fn new() -> Self {
        let use_system_fonts = cfg!(feature = "system-fonts");
        Self {
            inner: make_parley_font_context(use_system_fonts),
            custom_fonts: Arc::new(Vec::new()),
            custom_epoch: 0,
            use_system_fonts,
        }
    }

    /// Creates an empty [`FontContext`] with OS system font discovery disabled.
    ///
    /// Only fonts explicitly registered via [`Self::register_font`],
    /// [`Self::register_font_with_family`], or CSS `@font-face` rules will be available.
    /// This produces identical, OS-independent font resolution on native servers and `wasm32`.
    #[must_use]
    pub fn new_without_system_fonts() -> Self {
        Self {
            inner: make_parley_font_context(false),
            custom_fonts: Arc::new(Vec::new()),
            custom_epoch: 0,
            use_system_fonts: false,
        }
    }

    /// Returns `true` if this font context was initialized with OS system font discovery enabled.
    #[must_use]
    pub fn uses_system_fonts(&self) -> bool {
        self.use_system_fonts
    }

    /// Returns the number of custom font files registered in this context.
    #[must_use]
    pub fn custom_font_count(&self) -> usize {
        self.custom_fonts.len()
    }

    /// Returns shared byte slices of all registered custom SFNT font binaries
    /// (for forwarding to inline `<svg><text>` rendering).
    #[must_use]
    pub fn custom_font_bytes(&self) -> Vec<Arc<[u8]>> {
        self.custom_fonts
            .iter()
            .map(|(blob, _)| Arc::<[u8]>::from(blob.data()))
            .collect()
    }

    /// Registers an in-memory OpenType/TrueType/WOFF/WOFF2 font file (`.ttf`, `.otf`, `.ttc`,
    /// `.woff`, `.woff2`) so it can be matched by CSS `font-family` rules.
    pub fn register_font(&mut self, data: Vec<u8>) {
        let Some(sfnt) = fonts::decode_font_bytes(data) else {
            return;
        };
        self.register_sfnt_with_override(sfnt, None);
    }

    /// Registers an in-memory font file (`.ttf`, `.otf`, `.ttc`, `.woff`, `.woff2`) under
    /// an explicit CSS `font-family` alias name.
    pub fn register_font_with_family(&mut self, data: Vec<u8>, family_name: Option<&str>) {
        let Some(sfnt) = fonts::decode_font_bytes(data) else {
            return;
        };
        let ov = family_name.map(|name| OwnedFontOverride {
            family_name: Some(name.to_string()),
            ..OwnedFontOverride::default()
        });
        self.register_sfnt_with_override(sfnt, ov);
    }

    pub(crate) fn register_sfnt_with_override(
        &mut self,
        sfnt: Vec<u8>,
        info_override: Option<OwnedFontOverride>,
    ) {
        let blob: Blob<u8> = sfnt.into();
        let ov = info_override.as_ref().map(OwnedFontOverride::as_fontique);
        let registered = self.inner.collection.register_fonts(blob.clone(), ov);
        let family_ids: Vec<FamilyId> = registered.into_iter().map(|(id, _)| id).collect();
        populate_empty_generic_families(&mut self.inner.collection, &family_ids);
        Arc::make_mut(&mut self.custom_fonts).push((blob, info_override));
        self.custom_epoch = CUSTOM_FONT_EPOCH.fetch_add(1, Ordering::Relaxed) + 1;
    }

    /// Creates a fresh isolated [`FontContext`] containing all custom fonts already registered
    /// on `self`, without sharing mutable `fontique` collection state.
    pub(crate) fn isolated_copy(&self) -> Self {
        let mut isolated = Self {
            inner: make_parley_font_context(self.use_system_fonts),
            custom_fonts: Arc::new(Vec::new()),
            custom_epoch: 0,
            use_system_fonts: self.use_system_fonts,
        };
        for (blob, info_override) in self.custom_fonts.iter() {
            let ov = info_override.as_ref().map(OwnedFontOverride::as_fontique);
            let registered = isolated.inner.collection.register_fonts(blob.clone(), ov);
            let family_ids: Vec<FamilyId> = registered.into_iter().map(|(id, _)| id).collect();
            populate_empty_generic_families(&mut isolated.inner.collection, &family_ids);
            Arc::make_mut(&mut isolated.custom_fonts).push((blob.clone(), info_override.clone()));
        }
        if !self.custom_fonts.is_empty() {
            isolated.custom_epoch = CUSTOM_FONT_EPOCH.fetch_add(1, Ordering::Relaxed) + 1;
        }
        isolated
    }

    /// Returns a mutable reference to the underlying `parley::FontContext`.
    pub(crate) fn as_parley_mut(&mut self) -> &mut parley::FontContext {
        &mut self.inner
    }

    /// Returns a cheap cloneable sync token for Rayon worker threads.
    #[cfg_attr(not(feature = "parallel"), allow(clippy::unused_self))]
    pub(crate) fn worker_sync(&self) -> WorkerFontSync {
        #[cfg(feature = "parallel")]
        {
            WorkerFontSync {
                epoch: self.custom_epoch,
                use_system_fonts: self.use_system_fonts,
                custom_fonts: Arc::clone(&self.custom_fonts),
            }
        }
        #[cfg(not(feature = "parallel"))]
        {
            WorkerFontSync {}
        }
    }
}

/// A 2D axis-aligned rectangle in PDF points (top-left origin within a page).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: Pt,
    pub y: Pt,
    pub width: Pt,
    pub height: Pt,
}

/// Zero-copy, ref-counted handle to a resolved OpenType font face and optional
/// variable-font axis coordinates.
#[derive(Clone)]
pub struct FontRef {
    /// Unique identifier of the underlying font data blob (for backend font caching).
    pub id: u64,
    /// Shared raw font file bytes.
    pub data: Arc<dyn AsRef<[u8]> + Send + Sync>,
    /// Face index inside a TrueType collection (0 for standalone font files).
    pub index: u32,
    /// User-space OpenType variation axis settings (e.g. `(*b"wght", 700.0)`).
    pub variations: Vec<([u8; 4], f32)>,
}

impl fmt::Debug for FontRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FontRef")
            .field("id", &self.id)
            .field("index", &self.index)
            .field("variations", &self.variations)
            .finish_non_exhaustive()
    }
}

impl PartialEq for FontRef {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.index == other.index && self.variations == other.variations
    }
}

/// A single shaped OpenType glyph positioned within a [`ShapedGlyphRun`].
#[derive(Debug, Clone, PartialEq)]
pub struct ShapedGlyph {
    /// Font-local glyph ID.
    pub glyph_id: u32,
    /// Horizontal advance in PDF points.
    pub x_advance: f32,
    /// Horizontal placement offset in PDF points.
    pub x_offset: f32,
    /// Vertical placement offset in PDF points (layout space, Y-down).
    pub y_offset: f32,
    /// Byte range within [`ShapedGlyphRun::text`] corresponding to this glyph's cluster.
    pub text_range: Range<usize>,
}

/// One resolved text decoration line (underline, overline, or line-through) attached to a glyph run.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RunDecorationLine {
    pub style: TextDecorationStyle,
    pub color: Color,
    /// Stroke thickness in PDF points.
    pub thickness: Pt,
    /// Vertical center offset from the run's baseline in PDF points (Y-down: positive = below baseline).
    pub y_offset: Pt,
}

/// Resolved text-decoration lines drawn across a [`ShapedGlyphRun`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RunDecorations {
    pub underline: Option<RunDecorationLine>,
    pub overline: Option<RunDecorationLine>,
    pub line_through: Option<RunDecorationLine>,
}

impl RunDecorations {
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.underline.is_none() && self.overline.is_none() && self.line_through.is_none()
    }
}

/// A contiguous run of shaped glyphs sharing one font, size, color, and baseline.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapedGlyphRun {
    pub font: FontRef,
    pub font_size: Pt,
    pub color: Color,
    /// Horizontal offset from the enclosing line fragment's `rect.x`.
    pub x_offset: Pt,
    /// Vertical offset of the baseline from the enclosing line fragment's `rect.y`.
    pub baseline_offset: Pt,
    /// Total horizontal advance of the run.
    pub advance: Pt,
    /// UTF-8 text covered by this run (used for PDF `/ToUnicode` and `/ActualText`).
    pub text: String,
    /// Positioned glyphs in visual paint order.
    pub glyphs: Vec<ShapedGlyph>,
    /// Resolved text-decoration lines (underline, overline, line-through) for this run.
    pub decorations: RunDecorations,
    /// Whether this run is visually painted (`false` for `visibility: hidden` while preserving advance/layout).
    pub visible: bool,
    /// Optional exact `DeviceCMYK` text color (when authored with `device-cmyk(...)`).
    pub cmyk_color: Option<CmykColor>,
    /// Resolved CSS `text-shadow` layers painted behind this glyph run.
    pub text_shadows: Vec<TextShadow>,
    /// Optional `<a href="...">` target covering this glyph run.
    pub link_href: Option<String>,
    /// Optional logical structure element owning this glyph run (for Tagged PDF / PDF/UA).
    pub struct_node: Option<StructNodeId>,
    /// Optional enclosing `StructRole::Link` element when this run lies inside `<a href="...">`.
    pub link_struct_node: Option<StructNodeId>,
}

/// A single wrapped, shaped text line produced by the inline formatter.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapedLine {
    pub height: Pt,
    pub baseline: Pt,
    pub runs: Vec<ShapedGlyphRun>,
}

/// A resolved CSS `background-image` layer ready for painting.
#[derive(Debug, Clone, PartialEq)]
pub enum ResolvedBackgroundLayer {
    LinearGradient {
        direction: GradientDirection,
        stops: Vec<GradientStop>,
        repeating: bool,
    },
    RadialGradient {
        shape: RadialShape,
        size: RadialSize,
        position: BackgroundPosition,
        stops: Vec<GradientStop>,
        repeating: bool,
    },
    ConicGradient {
        from_angle: f32,
        position: BackgroundPosition,
        stops: Vec<GradientStop>,
        repeating: bool,
    },
    Image {
        source: ImageSource,
        natural_width: Pt,
        natural_height: Pt,
        size: BackgroundSize,
        position: BackgroundPosition,
        repeat: BackgroundRepeat,
    },
}

/// Content rendered inside a laid-out [`Fragment`].
#[derive(Debug, Clone, PartialEq)]
pub enum FragmentKind {
    /// A box background fill, background image/gradient layers, CSS borders, and box shadows
    /// (already sliced across page breaks).
    Box {
        background: Color,
        background_layers: Vec<ResolvedBackgroundLayer>,
        borders: Borders,
        border_radius: CornerRadii,
        box_shadows: Vec<BoxShadow>,
    },
    /// A shaped line of text composed of zero or more [`ShapedGlyphRun`]s.
    TextLine {
        runs: Vec<ShapedGlyphRun>,
        baseline: Pt,
    },
    /// A positioned raster image (PNG/JPEG) or vector SVG fragment.
    Image {
        source: ImageSource,
        clip_rect: Option<Rect>,
    },
    /// Pushes a rectangular or rounded-rectangle clipping region (`fragment.rect` + `radii`).
    PushClip { radii: CornerRadii },
    /// Pushes a CSS `clip-path` basic shape clipped against `fragment.rect` (popped by [`Self::PopClip`]).
    PushClipPath { shape: ClipPath },
    /// Pops the most recently pushed clipping region.
    PopClip,
    /// Pushes exact `DeviceCMYK` overrides for the following box/rule fill and borders.
    PushBoxCmyk {
        background: Option<CmykColor>,
        borders: BorderCmykColors,
    },
    /// Pops the most recently pushed box `DeviceCMYK` override.
    PopBoxCmyk,
    /// Stroked CSS `outline` drawn outside `fragment.rect` (border box) with zero layout impact.
    Outline {
        side: BorderSide,
        offset: Pt,
        border_radius: CornerRadii,
        cmyk: Option<CmykColor>,
    },
    /// Pushes an isolated opacity group (`0.0..=1.0`).
    PushOpacity(f32),
    /// Pops the most recently pushed opacity group.
    PopOpacity,
    /// Pushes a CSS `mix-blend-mode` compositing state.
    PushBlendMode(MixBlendMode),
    /// Pops the most recently pushed blend mode.
    PopBlendMode,
    /// Pushes a 2D affine transformation matrix `[a, b, c, d, tx, ty]` in PDF points.
    PushTransform([f32; 6]),
    /// Pops the most recently pushed transformation matrix.
    PopTransform,
}

/// A single positioned fragment placed onto a specific page.
#[derive(Debug, Clone, PartialEq)]
pub struct Fragment {
    pub rect: Rect,
    pub kind: FragmentKind,
    /// Semantic structure or artifact tag (populated when accessibility tagging is enabled).
    pub tag: FragmentTag,
}

/// Target of a clickable PDF link annotation.
#[derive(Debug, Clone, PartialEq)]
pub enum LinkTarget {
    /// External URI (`https://...`, `http://...`, `mailto:...`).
    Uri(String),
    /// Internal document destination (0-based page index and top-left point in PDF points).
    Internal {
        page_index: usize,
        x: Pt,
        y: Pt,
        anchor: Option<String>,
    },
}

/// A clickable link region positioned on a single page.
#[derive(Debug, Clone, PartialEq)]
pub struct LinkAnnotation {
    pub rect: Rect,
    pub target: LinkTarget,
    pub alt_text: Option<String>,
    /// Optional `StructRole::Link` structure element owning this annotation.
    pub struct_node: Option<StructNodeId>,
}

/// A named anchor target (`id="..."`) resolved to its physical page and coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct NamedAnchor {
    pub name: String,
    pub page_index: usize,
    pub x: Pt,
    pub y: Pt,
}

/// A hierarchical PDF bookmark (document outline entry).
#[derive(Debug, Clone, PartialEq)]
pub struct BookmarkItem {
    pub title: String,
    pub level: u8,
    pub page_index: usize,
    pub x: Pt,
    pub y: Pt,
    pub open: bool,
}

/// Pre-press page box and printer mark settings resolved from `@page`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PrepressSettings {
    /// Effective bleed extent around the finished trim page (PDF points).
    pub bleed: Pt,
    /// Printer marks requested (`crop`, `cross`).
    pub marks: PageMarks,
    /// Optional exact `DeviceCMYK` color for the `@page` background.
    pub background_cmyk: Option<CmykColor>,
}

impl PrepressSettings {
    /// Returns `true` when no bleed expansion or printer marks are active.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.bleed.raw() <= 0.0 && self.marks.is_none()
    }

    /// Returns `(offset_x, offset_y, media_width, media_height)` placing the logical
    /// trim page at `(offset_x, offset_y)` inside the expanded PDF `MediaBox`.
    #[must_use]
    pub fn page_geometry(self, trim_size: PageSize) -> (f32, f32, f32, f32) {
        let tw = trim_size.width.raw();
        let th = trim_size.height.raw();
        if self.is_empty() {
            return (0.0, 0.0, tw, th);
        }
        let bleed = self.bleed.raw().max(0.0);
        let margin = if self.marks.is_none() {
            bleed
        } else {
            bleed.max(18.0) + 12.0
        };
        (margin, margin, tw + 2.0 * margin, th + 2.0 * margin)
    }
}

/// A single paginated page containing its resolved fragments and link annotations.
#[derive(Debug, Clone, PartialEq)]
pub struct PageFragment {
    pub page_number: usize,
    pub page_name: Option<String>,
    pub is_blank: bool,
    pub style: PageStyle,
    pub prepress: PrepressSettings,
    pub fragments: Vec<Fragment>,
    pub links: Vec<LinkAnnotation>,
}

/// Output of the fragmentation-first layout pass.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutDocument {
    pub pages: Vec<PageFragment>,
    pub bookmarks: Vec<BookmarkItem>,
    pub anchors: Vec<NamedAnchor>,
    pub title: Option<String>,
    /// Document-level PDF/XMP metadata extracted from HTML `<html>` and `<head>`.
    pub metadata: DocumentMetadata,
    /// Logical PDF structure tree (populated when accessibility tagging is enabled).
    pub struct_tree: StructTree,
    /// Decoded SFNT binaries of custom & `@font-face` fonts active during layout
    /// (forwarded to the PDF backend so inline `<svg><text>` can render without system fonts).
    pub custom_fonts: Vec<Arc<[u8]>>,
}

/// Microsecond timing breakdown of the layout pass for profiling & flamegraphs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LayoutTimings {
    pub block_tree_us: u64,
    pub table_sizing_us: u64,
    pub table_cell_layout_us: u64,
    pub table_emit_us: u64,
    pub paginate_other_us: u64,
    pub margin_boxes_us: u64,
    pub links_us: u64,
    pub total_us: u64,
}

/// Performs fragmentation-first layout and line-level pagination on a parsed DOM
/// and resolved [`StyleTree`].
///
/// # Errors
/// Returns [`LayoutError::PageBudgetExceeded`] if pagination exceeds `max_pages`.
pub fn layout_document(
    doc: &Document,
    style_tree: &StyleTree,
    font_cx: &mut FontContext,
    max_pages: usize,
) -> Result<LayoutDocument, LayoutError> {
    layout_document_with_base_dir(doc, style_tree, font_cx, max_pages, None)
}

/// Performs fragmentation-first layout and line-level pagination, optionally resolving
/// relative `<img>` file paths against `base_dir`.
///
/// # Errors
/// Returns [`LayoutError::PageBudgetExceeded`] if pagination exceeds `max_pages`.
pub fn layout_document_with_base_dir(
    doc: &Document,
    style_tree: &StyleTree,
    font_cx: &mut FontContext,
    max_pages: usize,
    base_dir: Option<&Path>,
) -> Result<LayoutDocument, LayoutError> {
    let (layout, _) = layout_document_profiled(doc, style_tree, font_cx, max_pages, base_dir)?;
    Ok(layout)
}

/// Performs fragmentation-first layout and returns both the [`LayoutDocument`]
/// and a microsecond-resolution [`LayoutTimings`] breakdown.
///
/// # Errors
/// Returns [`LayoutError::PageBudgetExceeded`] or [`LayoutError::NestingDepthExceeded`]
/// if configured budgets are exceeded.
pub fn layout_document_profiled(
    doc: &Document,
    style_tree: &StyleTree,
    font_cx: &mut FontContext,
    max_pages: usize,
    base_dir: Option<&Path>,
) -> Result<(LayoutDocument, LayoutTimings), LayoutError> {
    layout_document_profiled_with_depth(
        doc,
        style_tree,
        font_cx,
        max_pages,
        DEFAULT_MAX_NESTING_DEPTH,
        base_dir,
    )
}

/// Performs fragmentation-first layout with explicit `max_pages` and `max_nesting_depth`
/// budgets, returning both the [`LayoutDocument`] and [`LayoutTimings`].
///
/// # Errors
/// Returns [`LayoutError::PageBudgetExceeded`] or [`LayoutError::NestingDepthExceeded`]
/// if configured budgets are exceeded.
pub fn layout_document_profiled_with_depth(
    doc: &Document,
    style_tree: &StyleTree,
    font_cx: &mut FontContext,
    max_pages: usize,
    max_nesting_depth: usize,
    base_dir: Option<&Path>,
) -> Result<(LayoutDocument, LayoutTimings), LayoutError> {
    layout_document_profiled_with_options(
        doc,
        style_tree,
        font_cx,
        max_pages,
        max_nesting_depth,
        base_dir,
        false,
    )
}

/// Performs fragmentation-first layout with explicit resource budgets and optional
/// semantic accessibility structure tree generation (`enable_tagging`).
///
/// # Errors
/// Returns [`LayoutError::PageBudgetExceeded`] or [`LayoutError::NestingDepthExceeded`]
/// if configured budgets are exceeded.
pub fn layout_document_profiled_with_options(
    doc: &Document,
    style_tree: &StyleTree,
    font_cx: &mut FontContext,
    max_pages: usize,
    max_nesting_depth: usize,
    base_dir: Option<&Path>,
    enable_tagging: bool,
) -> Result<(LayoutDocument, LayoutTimings), LayoutError> {
    layout_document_profiled_with_resources(
        doc,
        style_tree,
        font_cx,
        max_pages,
        max_nesting_depth,
        base_dir,
        None,
        enable_tagging,
    )
}

/// Performs fragmentation-first layout with explicit resource budgets, an optional
/// virtual [`ResourceLoader`], and optional semantic accessibility structure tree generation.
///
/// # Errors
/// Returns [`LayoutError::PageBudgetExceeded`] or [`LayoutError::NestingDepthExceeded`]
/// if configured budgets are exceeded.
#[allow(clippy::too_many_arguments)]
pub fn layout_document_profiled_with_resources(
    doc: &Document,
    style_tree: &StyleTree,
    font_cx: &mut FontContext,
    max_pages: usize,
    max_nesting_depth: usize,
    base_dir: Option<&Path>,
    resource_loader: Option<&dyn ResourceLoader>,
    enable_tagging: bool,
) -> Result<(LayoutDocument, LayoutTimings), LayoutError> {
    let assets = AssetContext::new(base_dir, resource_loader);
    let mut scoped_font_cx = if style_tree.font_faces().is_empty() {
        None
    } else {
        let mut isolated = font_cx.isolated_copy();
        let _ = fonts::load_font_faces(style_tree.font_faces(), assets, &mut isolated);
        Some(isolated)
    };
    let active_font_cx = scoped_font_cx.as_mut().unwrap_or(font_cx);
    let custom_fonts = active_font_cx.custom_font_bytes();
    let worker_sync = active_font_cx.worker_sync();
    let (mut layout, timings) = block::layout_tree(
        doc,
        style_tree,
        active_font_cx.as_parley_mut(),
        worker_sync,
        max_pages,
        max_nesting_depth,
        assets,
        enable_tagging,
    )?;
    layout.custom_fonts = custom_fonts;
    Ok((layout, timings))
}

#[cfg(test)]
mod tests {
    use super::*;
    use charta_css::{Stylesheet, parser::parse_stylesheet_into, resolve_styles};

    fn layout_html(html: &str, max_pages: usize) -> Result<LayoutDocument, LayoutError> {
        let doc = Document::parse_html(html).unwrap();
        let mut sheet = Stylesheet::default();
        for css in doc.style_sheets() {
            parse_stylesheet_into(&css, &mut sheet);
        }
        let style_tree = resolve_styles(&doc, &sheet, PageStyle::default());
        let mut font_cx = FontContext::new();
        layout_document(&doc, &style_tree, &mut font_cx, max_pages)
    }

    fn count_text_lines(page: &PageFragment) -> usize {
        page.fragments
            .iter()
            .filter(|f| matches!(f.kind, FragmentKind::TextLine { .. }))
            .count()
    }

    fn page_text(page: &PageFragment) -> String {
        let mut out = String::new();
        for frag in &page.fragments {
            if let FragmentKind::TextLine { runs, .. } = &frag.kind {
                for run in runs {
                    out.push_str(&run.text);
                }
                out.push('\n');
            }
        }
        out
    }

    #[test]
    fn wraps_long_paragraph_into_multiple_shaped_lines() {
        let html = r"
            <style>
              @page { size: 220pt 400pt; margin: 20pt; }
              p { font-size: 12pt; line-height: 1.4; }
            </style>
            <p>Charta shapes Unicode text with Parley and Fontique and wraps long paragraphs cleanly across multiple lines inside the printable page width.</p>
        ";
        let layout = layout_html(html, 10).unwrap();
        assert_eq!(layout.pages.len(), 1);
        let line_count = count_text_lines(&layout.pages[0]);
        assert!(
            line_count >= 4,
            "expected paragraph to wrap into >= 4 lines, got {line_count}"
        );
        // Every line must carry real shaped glyphs with non-zero advance.
        for frag in &layout.pages[0].fragments {
            if let FragmentKind::TextLine { runs, .. } = &frag.kind {
                assert_ne!(runs.len(), 0);
                assert!(runs.iter().any(|r| !r.glyphs.is_empty()));
            }
        }
    }

    #[test]
    fn honors_orphans_and_widows_on_line_level_split() {
        // Content height = 120pt.
        // Spacer block = 60pt (leaves 60pt remaining = fits 3 lines of 20pt each).
        // Paragraph has 5 lines (forced via <br>), line-height = 20pt (font-size 10pt * 2.0):
        // With orphans: 2, widows: 3 -> fitting 3 leaves only 2 (< widows=3), so
        // adjusted = 5 - 3 = 2 (>= orphans=2) => 2 lines on page 1, 3 lines on page 2!
        let html = r"
            <style>
              @page { size: 300pt 160pt; margin: 20pt; }
              body { margin: 0; font-size: 10pt; line-height: 2.0; }
              .spacer { padding-top: 60pt; }
              p { margin: 0; orphans: 2; widows: 3; }
            </style>
            <div class='spacer'></div>
            <p>Line 1<br>Line 2<br>Line 3<br>Line 4<br>Line 5</p>
        ";
        let layout = layout_html(html, 10).unwrap();
        assert_eq!(layout.pages.len(), 2);
        assert_eq!(count_text_lines(&layout.pages[0]), 2);
        assert_eq!(count_text_lines(&layout.pages[1]), 3);
    }

    #[test]
    fn moves_entire_paragraph_when_orphans_cannot_be_satisfied() {
        // Content height = 100pt. Spacer = 80pt (leaves 20pt = only 1 line fits).
        // Paragraph has 4 lines with orphans: 2 => cannot put 1 orphan line on page 1,
        // so all 4 lines move to page 2!
        let html = r"
            <style>
              @page { size: 300pt 140pt; margin: 20pt; }
              body { margin: 0; font-size: 10pt; line-height: 2.0; }
              .spacer { padding-top: 80pt; }
              p { margin: 0; orphans: 2; widows: 2; }
            </style>
            <div class='spacer'></div>
            <p>Line A<br>Line B<br>Line C<br>Line D</p>
        ";
        let layout = layout_html(html, 10).unwrap();
        assert_eq!(layout.pages.len(), 2);
        assert_eq!(count_text_lines(&layout.pages[0]), 0);
        assert_eq!(count_text_lines(&layout.pages[1]), 4);
    }

    #[test]
    fn honors_break_before_always_and_break_inside_avoid() {
        let html = r"
            <style>
              @page { size: 300pt 200pt; margin: 20pt; }
              body { margin: 0; font-size: 10pt; line-height: 2.0; }
              .page2 { break-before: always; }
              .card { break-inside: avoid; border: 1pt solid #000; padding: 4pt; }
            </style>
            <p>Intro</p>
            <div class='page2'>Starts on page 2</div>
        ";
        let layout = layout_html(html, 10).unwrap();
        assert_eq!(layout.pages.len(), 2);
        assert!(page_text(&layout.pages[0]).contains("Intro"));
        assert!(!page_text(&layout.pages[0]).contains("Starts on page 2"));
        assert!(page_text(&layout.pages[1]).contains("Starts on page 2"));
    }

    #[test]
    fn honors_break_after_avoid_on_headings() {
        // Content height = 100pt. Spacer = 60pt (leaves 40pt).
        // Heading = 20pt (break-after: avoid), followed by paragraph with 2 lines (40pt, orphans=2).
        // Combined keep height = 20 + 40 = 60pt > 40pt remaining => heading moves to page 2!
        let html = r"
            <style>
              @page { size: 300pt 140pt; margin: 20pt; }
              body { margin: 0; font-size: 10pt; line-height: 2.0; }
              .spacer { padding-top: 60pt; }
              h2 { margin: 0; font-size: 10pt; line-height: 2.0; break-after: avoid; }
              p { margin: 0; orphans: 2; widows: 2; }
            </style>
            <div class='spacer'></div>
            <h2>Section Heading</h2>
            <p>First line<br>Second line</p>
        ";
        let layout = layout_html(html, 10).unwrap();
        assert_eq!(layout.pages.len(), 2);
        assert!(!page_text(&layout.pages[0]).contains("Section Heading"));
        assert!(page_text(&layout.pages[1]).contains("Section Heading"));
        assert!(page_text(&layout.pages[1]).contains("First line"));
    }

    #[test]
    fn enforces_page_budget() {
        let html = r"
            <style>
              @page { size: 200pt 100pt; margin: 20pt; }
              p { break-before: always; }
            </style>
            <p>Page 1</p><p>Page 2</p><p>Page 3</p><p>Page 4</p>
        ";
        assert_eq!(
            layout_html(html, 2),
            Err(LayoutError::PageBudgetExceeded { limit: 2 })
        );
    }

    fn find_text_rect(page: &PageFragment, needle: &str) -> Option<Rect> {
        for frag in &page.fragments {
            if let FragmentKind::TextLine { runs, .. } = &frag.kind {
                let text: String = runs.iter().map(|r| r.text.as_str()).collect();
                if text.contains(needle) {
                    return Some(frag.rect);
                }
            }
        }
        None
    }

    #[test]
    fn table_auto_vs_fixed_column_sizing() {
        // Auto layout: long Description column gets significantly more width than short Qty column.
        let auto_html = r"
            <style>
              @page { size: 440pt 300pt; margin: 20pt; }
              table { width: 100%; border-collapse: collapse; font-size: 10pt; }
              td, th { padding: 4pt; }
            </style>
            <table>
              <tr><th>Description</th><th>Qty</th></tr>
              <tr><td>Enterprise PDF Typesetting Engine Annual License</td><td>1</td></tr>
            </table>
        ";
        let auto_layout = layout_html(auto_html, 5).unwrap();
        let desc_rect = find_text_rect(&auto_layout.pages[0], "Enterprise").unwrap();
        let qty_rect = find_text_rect(&auto_layout.pages[0], "Qty").unwrap();
        assert!(
            desc_rect.width.raw() > qty_rect.width.raw() * 2.0,
            "auto layout should allocate much wider column to Description ({}) than Qty ({})",
            desc_rect.width.raw(),
            qty_rect.width.raw()
        );

        // Fixed layout: <col> widths strictly determine column widths regardless of cell content.
        let fixed_html = r"
            <style>
              @page { size: 440pt 300pt; margin: 20pt; }
              table { width: 400pt; table-layout: fixed; border-collapse: collapse; font-size: 10pt; }
              td { padding: 0; }
            </style>
            <table>
              <colgroup><col style='width: 100pt'><col></colgroup>
              <tr><td>Short</td><td>Second column takes remaining 300pt</td></tr>
            </table>
        ";
        let fixed_layout = layout_html(fixed_html, 5).unwrap();
        let c1 = find_text_rect(&fixed_layout.pages[0], "Short").unwrap();
        let c2 = find_text_rect(&fixed_layout.pages[0], "Second column").unwrap();
        assert!(
            (c1.width.raw() - 100.0).abs() < 1.0,
            "col1 width={}",
            c1.width.raw()
        );
        assert!(
            (c2.width.raw() - 300.0).abs() < 1.0,
            "col2 width={}",
            c2.width.raw()
        );
        assert!((c2.x.raw() - (c1.x.raw() + 100.0)).abs() < 1.0);
    }

    #[test]
    fn table_colspan_and_rowspan_occupancy_and_alignment() {
        let html = r"
            <style>
              @page { size: 340pt 400pt; margin: 20pt; }
              table { width: 300pt; table-layout: fixed; border-collapse: collapse; font-size: 10pt; line-height: 1.5; }
              th, td { border: 1pt solid #000; padding: 4pt; vertical-align: top; }
              .bottom { vertical-align: bottom; }
            </style>
            <table>
              <thead>
                <tr>
                  <th rowspan='2'>Group</th>
                  <th colspan='2'>Metrics</th>
                </tr>
                <tr>
                  <th>Q1</th>
                  <th>Q2</th>
                </tr>
              </thead>
              <tbody>
                <tr>
                  <td rowspan='0' class='bottom'>SpanAll</td>
                  <td>R1C1</td>
                  <td>R1C2</td>
                </tr>
                <tr>
                  <td>R2C1</td>
                  <td>R2C2</td>
                </tr>
              </tbody>
            </table>
        ";
        let layout = layout_html(html, 5).unwrap();
        assert_eq!(layout.pages.len(), 1);
        let page = &layout.pages[0];

        let group = find_text_rect(page, "Group").unwrap();
        let metrics = find_text_rect(page, "Metrics").unwrap();
        let q1 = find_text_rect(page, "Q1").unwrap();
        let q2 = find_text_rect(page, "Q2").unwrap();
        let span_all = find_text_rect(page, "SpanAll").unwrap();
        let r1c1 = find_text_rect(page, "R1C1").unwrap();
        let r2c1 = find_text_rect(page, "R2C1").unwrap();

        // `Metrics` spans columns 1 and 2 (width ~ 2x single column).
        assert!(
            metrics.width.raw() > q1.width.raw() * 1.8,
            "colspan=2 Metrics width={} should be ~2x Q1 width={}",
            metrics.width.raw(),
            q1.width.raw()
        );
        // Q1 and Q2 sit to the right of Group, below Metrics.
        assert!(q1.x.raw() > group.x.raw() + 50.0);
        assert!(q2.x.raw() > q1.x.raw() + 50.0);
        assert!(q1.y.raw() > metrics.y.raw());

        // `SpanAll` has `rowspan="0"` + `vertical-align: bottom`, so its text sits near R2C1, below R1C1!
        assert!(
            span_all.y.raw() > r1c1.y.raw() + 5.0,
            "bottom-aligned rowspan=0 text y={} should sit below R1C1 y={}",
            span_all.y.raw(),
            r1c1.y.raw()
        );
        assert!((span_all.y.raw() - r2c1.y.raw()).abs() < 4.0);
    }

    #[test]
    fn table_collapsed_borders_conflict_resolution_and_hidden() {
        let html = r"
            <style>
              @page { size: 340pt 300pt; margin: 20pt; }
              table { width: 300pt; table-layout: fixed; border-collapse: collapse; border: 1pt solid #000000; }
              td { padding: 4pt; border: 1pt solid #888888; }
              .wide { border-right: 4pt solid #ff0000; }
              .hidden-edge { border-right: 1pt hidden #00ff00; }
            </style>
            <table>
              <tr>
                <td class='wide'>Left</td>
                <td class='hidden-edge'>Middle</td>
                <td>Right</td>
              </tr>
            </table>
        ";
        let layout = layout_html(html, 5).unwrap();
        let page = &layout.pages[0];

        // 1. The 4pt red border between Left and Middle must win over Middle's 1pt gray left border.
        let saw_red_4pt_vertical = page.fragments.iter().any(|f| {
            matches!(
                f.kind,
                FragmentKind::Box { borders, .. }
                if borders.left.color == Color::rgb(255, 0, 0)
                    && (borders.left.width.raw() - 4.0).abs() < 0.05
            )
        });
        assert!(
            saw_red_4pt_vertical,
            "expected 4pt red collapsed border to win"
        );

        // 2. The `hidden` border between Middle (col 1) and Right (col 2) must suppress the shared edge.
        let middle = find_text_rect(page, "Middle").unwrap();
        let right = find_text_rect(page, "Right").unwrap();
        let boundary_x = (middle.x.raw() + middle.width.raw() + right.x.raw()) * 0.5;
        let has_border_at_hidden_seam = page.fragments.iter().any(|f| {
            matches!(
                f.kind,
                FragmentKind::Box { borders, .. }
                if borders.left.effective_width().raw() > 0.0
                    && (f.rect.x.raw() - boundary_x).abs() < 8.0
            )
        });
        assert!(
            !has_border_at_hidden_seam,
            "border-style: hidden must suppress the collapsed seam between Middle and Right"
        );
    }

    #[test]
    fn table_repeats_thead_and_tfoot_across_page_breaks() {
        use std::fmt::Write;
        let mut rows = String::new();
        for i in 1..=18 {
            let _ = write!(rows, "<tr><td>Row {i}</td><td>Value {i}</td></tr>");
        }
        let html = format!(
            r"
            <style>
              @page {{ size: 300pt 180pt; margin: 20pt; }}
              body {{ margin: 0; font-size: 10pt; line-height: 1.5; }}
              table {{ width: 100%; border-collapse: collapse; }}
              th, td {{ padding: 4pt; border-bottom: 1pt solid #ccc; }}
            </style>
            <table>
              <thead><tr><th>HDR-COL-A</th><th>HDR-COL-B</th></tr></thead>
              <tbody>{rows}</tbody>
              <tfoot><tr><td>FTR-TOTAL</td><td>END</td></tr></tfoot>
            </table>
        "
        );

        let layout = layout_html(&html, 20).unwrap();
        assert!(
            layout.pages.len() >= 3,
            "expected table to span >= 3 pages, got {}",
            layout.pages.len()
        );

        for page in &layout.pages {
            let txt = page_text(page);
            assert!(
                txt.contains("HDR-COL-A"),
                "page {} missing repeated <thead>",
                page.page_number
            );
            assert!(
                txt.contains("FTR-TOTAL"),
                "page {} missing repeated <tfoot>",
                page.page_number
            );
            // Verify header appears above footer on every page.
            let hdr_y = find_text_rect(page, "HDR-COL-A").unwrap().y.raw();
            let ftr_y = find_text_rect(page, "FTR-TOTAL").unwrap().y.raw();
            assert!(
                hdr_y < ftr_y,
                "page {}: header y={hdr_y} must be above footer y={ftr_y}",
                page.page_number
            );
        }

        // Every body row 1..=18 appears exactly once across all pages.
        let all_text: String = layout.pages.iter().map(page_text).collect();
        for i in 1..=18 {
            let marker = format!("Row {i}\n");
            let count = all_text.matches(&marker).count();
            assert_eq!(count, 1, "expected Row {i} exactly once, found {count}");
        }
    }

    #[test]
    fn table_keeps_rowspan_cluster_intact_across_page_break() {
        // Content height = 100pt. Each single row = 20pt (font 10pt * 1.4 = 14pt + 6pt pad).
        // Row 1 (20pt) + Row 2 (20pt) + Row 3 (20pt) = 60pt; leaves 40pt.
        // Next is a 3-row rowspan cluster (60pt > 40pt remaining) -> entire cluster must move to page 2!
        let html = r"
            <style>
              @page { size: 300pt 140pt; margin: 20pt; }
              body { margin: 0; font-size: 10pt; line-height: 1.4; }
              table { width: 100%; border-collapse: collapse; }
              td { padding: 3pt; }
            </style>
            <table>
              <tbody>
                <tr><td>R1</td><td>A</td></tr>
                <tr><td>R2</td><td>B</td></tr>
                <tr><td>R3</td><td>C</td></tr>
                <tr><td rowspan='3'>CLUSTER</td><td>C1</td></tr>
                <tr><td>C2</td></tr>
                <tr><td>C3</td></tr>
              </tbody>
            </table>
        ";
        let layout = layout_html(html, 5).unwrap();
        assert_eq!(layout.pages.len(), 2);
        let p1 = page_text(&layout.pages[0]);
        let p2 = page_text(&layout.pages[1]);
        assert!(p1.contains("R1") && p1.contains("R3"));
        assert!(!p1.contains("CLUSTER") && !p1.contains("C1"));
        assert!(
            p2.contains("CLUSTER") && p2.contains("C1") && p2.contains("C2") && p2.contains("C3")
        );
    }

    #[test]
    fn table_honors_margin_left_auto_and_caption_and_nested_table() {
        let html = r"
            <style>
              @page { size: 440pt 400pt; margin: 20pt; }
              body { margin: 0; font-size: 10pt; }
              .totals { width: 40%; margin-left: auto; border-collapse: collapse; }
              td { padding: 4pt; }
              .nested { width: 100%; border-collapse: collapse; }
            </style>
            <table class='totals'>
              <caption>Invoice Totals</caption>
              <tr>
                <td>Outer</td>
                <td>
                  <table class='nested'>
                    <tr><td>InnerA</td><td>InnerB</td></tr>
                  </table>
                </td>
              </tr>
            </table>
        ";
        let layout = layout_html(html, 5).unwrap();
        assert_eq!(layout.pages.len(), 1);
        let page = &layout.pages[0];

        // Printable area is x=20..420 (width 400pt). 40% = 160pt -> right-aligned starts at x = 260pt!
        let outer = find_text_rect(page, "Outer").unwrap();
        assert!(
            outer.x.raw() >= 258.0,
            "margin-left: auto table should be right-aligned (outer x={})",
            outer.x.raw()
        );
        let caption = find_text_rect(page, "Invoice Totals").unwrap();
        assert!(
            caption.y.raw() < outer.y.raw(),
            "top caption must appear above rows"
        );
        let inner_a = find_text_rect(page, "InnerA").unwrap();
        let inner_b = find_text_rect(page, "InnerB").unwrap();
        assert!(inner_b.x.raw() > inner_a.x.raw());
    }

    #[test]
    fn flex_row_space_between_grow_and_wrap_tags() {
        let html = r"
            <style>
              @page { size: 440pt 400pt; margin: 20pt; }
              body { margin: 0; font-size: 10pt; }
              .hdr { display: flex; justify-content: space-between; margin-bottom: 10pt; }
              .cards { display: flex; gap: 10pt; margin-bottom: 10pt; }
              .card { flex: 1; padding: 6pt; border: 1pt solid #ccc; }
              .tags { display: flex; flex-wrap: wrap; gap: 4pt; width: 120pt; }
              .tag { padding: 2pt 6pt; background: #dbeafe; }
            </style>
            <div class='hdr'><span>LEFT-TITLE</span><span>RIGHT-DATE</span></div>
            <div class='cards'>
              <div class='card'>CardA</div>
              <div class='card'>CardB</div>
              <div class='card'>CardC</div>
            </div>
            <div class='tags'>
              <span class='tag'>Rust</span>
              <span class='tag'>Typography</span>
              <span class='tag'>WebAssembly</span>
              <span class='tag'>Pagination</span>
            </div>
        ";
        let layout = layout_html(html, 5).unwrap();
        assert_eq!(layout.pages.len(), 1);
        let page = &layout.pages[0];

        let left = find_text_rect(page, "LEFT-TITLE").unwrap();
        let right = find_text_rect(page, "RIGHT-DATE").unwrap();
        assert!(
            (left.y.raw() - right.y.raw()).abs() < 1.0,
            "space-between items should align on same row"
        );
        assert!(
            right.x.raw() > left.x.raw() + 200.0,
            "RIGHT-DATE (x={}) should sit far right of LEFT-TITLE (x={})",
            right.x.raw(),
            left.x.raw()
        );

        let ca = find_text_rect(page, "CardA").unwrap();
        let cb = find_text_rect(page, "CardB").unwrap();
        let cc = find_text_rect(page, "CardC").unwrap();
        assert!((ca.y.raw() - cb.y.raw()).abs() < 1.0 && (cb.y.raw() - cc.y.raw()).abs() < 1.0);
        assert!(cb.x.raw() > ca.x.raw() + 100.0 && cc.x.raw() > cb.x.raw() + 100.0);

        // Wrapped tags inside 120pt width must break onto at least 2 visual rows.
        let t_first = find_text_rect(page, "Rust").unwrap();
        let t_last = find_text_rect(page, "Pagination").unwrap();
        assert!(
            t_last.y.raw() > t_first.y.raw() + 10.0,
            "flex-wrap tags should wrap across multiple rows (first y={}, last y={})",
            t_first.y.raw(),
            t_last.y.raw()
        );
    }

    #[test]
    fn grid_layout_with_repeat_fr_span_and_pagination() {
        use std::fmt::Write;
        let mut cells = String::new();
        for i in 1..=16 {
            let _ = write!(cells, "<div class='cell'>GCell-{i}</div>");
        }
        let html = format!(
            r"
            <style>
              @page {{ size: 340pt 180pt; margin: 20pt; }}
              body {{ margin: 0; font-size: 10pt; line-height: 1.4; }}
              .grid {{ display: grid; grid-template-columns: repeat(2, 1fr); gap: 8pt; }}
              .banner {{ grid-column: 1 / span 2; padding: 6pt; background: #e2e8f0; }}
              .cell {{ padding: 6pt; border: 1pt solid #94a3b8; }}
            </style>
            <div class='grid'>
              <div class='banner'>GRID-BANNER</div>
              {cells}
            </div>
        "
        );
        let layout = layout_html(&html, 15).unwrap();
        assert!(
            layout.pages.len() >= 2,
            "expected multi-page fragmented grid, got {} pages",
            layout.pages.len()
        );

        // On page 1, banner spans full width while GCell-1 and GCell-2 sit side-by-side below it.
        let p1 = &layout.pages[0];
        let banner = find_text_rect(p1, "GRID-BANNER").unwrap();
        let c1 = find_text_rect(p1, "GCell-1").unwrap();
        let c2 = find_text_rect(p1, "GCell-2").unwrap();
        assert!(c1.y.raw() > banner.y.raw());
        assert!((c1.y.raw() - c2.y.raw()).abs() < 1.0);
        assert!(c2.x.raw() > c1.x.raw() + 100.0);

        // Every grid cell 1..=16 appears exactly once across all pages.
        let all_text: String = layout.pages.iter().map(page_text).collect();
        for i in 1..=16 {
            let marker = format!("GCell-{i}\n");
            assert_eq!(
                all_text.matches(&marker).count(),
                1,
                "expected GCell-{i} exactly once across paginated grid"
            );
        }
    }

    #[test]
    fn flex_two_column_layout_fragments_tall_column_across_pages() {
        use std::fmt::Write;
        let mut paras = String::new();
        for i in 1..=12 {
            let _ = write!(paras, "<p>MainPara-{i}</p>");
        }
        let html = format!(
            r"
            <style>
              @page {{ size: 340pt 180pt; margin: 20pt; }}
              body {{ margin: 0; font-size: 10pt; line-height: 1.5; }}
              .cols {{ display: flex; gap: 12pt; }}
              .side {{ width: 35%; background: #f3f4f6; padding: 6pt; }}
              .main {{ width: 65%; }}
              p {{ margin: 0 0 6pt 0; }}
            </style>
            <div class='cols'>
              <div class='side'>SIDEBAR-INFO</div>
              <div class='main'>{paras}</div>
            </div>
        "
        );
        let layout = layout_html(&html, 10).unwrap();
        assert!(
            layout.pages.len() >= 2,
            "expected tall two-column flex layout to paginate, got {} pages",
            layout.pages.len()
        );

        let p1 = &layout.pages[0];
        let side = find_text_rect(p1, "SIDEBAR-INFO").unwrap();
        let m1 = find_text_rect(p1, "MainPara-1").unwrap();
        assert!(m1.x.raw() > side.x.raw() + 80.0);

        let all_text: String = layout.pages.iter().map(page_text).collect();
        for i in 1..=12 {
            let marker = format!("MainPara-{i}\n");
            assert_eq!(all_text.matches(&marker).count(), 1);
        }
    }

    #[test]
    fn lays_out_inline_svg_and_png_data_uri_with_aspect_ratio() {
        // 1x1 red PNG encoded in base64.
        let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
        let html = format!(
            r##"
            <style>
              @page {{ size: 400pt 400pt; margin: 20pt; }}
              img {{ width: 80pt; height: 40pt; object-fit: contain; }}
            </style>
            <img src="data:image/png;base64,{png_b64}" />
            <svg width="200" height="100" viewBox="0 0 200 100" xmlns="http://www.w3.org/2000/svg">
              <rect x="0" y="0" width="200" height="100" fill="#3b82f6" />
            </svg>
        "##
        );
        let layout = layout_html(&html, 5).unwrap();
        assert_eq!(layout.pages.len(), 1);

        let images: Vec<_> = layout.pages[0]
            .fragments
            .iter()
            .filter(|f| matches!(f.kind, FragmentKind::Image { .. }))
            .collect();
        assert_eq!(
            images.len(),
            2,
            "expected 1 PNG img + 1 inline SVG fragment"
        );

        // 1x1 PNG inside 80x40 box with `object-fit: contain` centers as a 40x40 square!
        assert!(matches!(
            images[0].kind,
            FragmentKind::Image {
                source: ImageSource::Png(_),
                ..
            }
        ));
        assert!((images[0].rect.width.raw() - 40.0).abs() < 0.5);
        assert!((images[0].rect.height.raw() - 40.0).abs() < 0.5);

        // 200x100 px SVG -> 150pt x 75pt!
        assert!(matches!(
            images[1].kind,
            FragmentKind::Image {
                source: ImageSource::Svg(_),
                ..
            }
        ));
        assert!((images[1].rect.width.raw() - 150.0).abs() < 0.5);
        assert!((images[1].rect.height.raw() - 75.0).abs() < 0.5);
    }

    #[test]
    fn paged_media_all_16_margin_boxes_geometry() {
        let html = r#"
            <style>
              @page {
                size: 400pt 500pt;
                margin: 50pt 60pt 50pt 60pt;
                @top-left-corner { content: "TLC"; font-size: 8pt; }
                @top-left { content: "TL"; font-size: 8pt; }
                @top-center { content: "TC"; font-size: 8pt; }
                @top-right { content: "TR"; font-size: 8pt; }
                @top-right-corner { content: "TRC"; font-size: 8pt; }
                @right-top { content: "RT"; font-size: 8pt; }
                @right-middle { content: "RM"; font-size: 8pt; }
                @right-bottom { content: "RB"; font-size: 8pt; }
                @bottom-right-corner { content: "BRC"; font-size: 8pt; }
                @bottom-right { content: "BR"; font-size: 8pt; }
                @bottom-center { content: "BC"; font-size: 8pt; }
                @bottom-left { content: "BL"; font-size: 8pt; }
                @bottom-left-corner { content: "BLC"; font-size: 8pt; }
                @left-bottom { content: "LB"; font-size: 8pt; }
                @left-middle { content: "LM"; font-size: 8pt; }
                @left-top { content: "LT"; font-size: 8pt; }
              }
              body { margin: 0; font-size: 10pt; }
            </style>
            <p>BODY-CONTENT</p>
        "#;
        let layout = layout_html(html, 5).unwrap();
        assert_eq!(layout.pages.len(), 1);
        let page = &layout.pages[0];

        for marker in [
            "TLC",
            "TL",
            "TC",
            "TR",
            "TRC",
            "RT",
            "RM",
            "RB",
            "BRC",
            "BR",
            "BC",
            "BL",
            "BLC",
            "LB",
            "LM",
            "LT",
            "BODY-CONTENT",
        ] {
            assert!(
                find_text_rect(page, marker).is_some(),
                "expected margin/body box '{marker}' to render"
            );
        }

        // Verify corner & edge positions live strictly in their respective margin bands.
        let tlc = find_text_rect(page, "TLC").unwrap();
        let tc = find_text_rect(page, "TC").unwrap();
        let trc = find_text_rect(page, "TRC").unwrap();
        let bc = find_text_rect(page, "BC").unwrap();
        let lm = find_text_rect(page, "LM").unwrap();
        let rm = find_text_rect(page, "RM").unwrap();
        let body = find_text_rect(page, "BODY-CONTENT").unwrap();

        assert!(tlc.x.raw() < 60.0 && tlc.y.raw() < 50.0);
        assert!(tc.y.raw() < 50.0 && tc.x.raw() >= 60.0 && tc.x.raw() < 340.0);
        assert!(trc.x.raw() >= 340.0 && trc.y.raw() < 50.0);
        assert!(bc.y.raw() >= 450.0);
        assert!(lm.x.raw() < 60.0 && lm.y.raw() > 100.0 && lm.y.raw() < 400.0);
        assert!(rm.x.raw() >= 340.0 && rm.y.raw() > 100.0 && rm.y.raw() < 400.0);
        assert!(body.x.raw() >= 60.0 && body.y.raw() >= 50.0);
    }

    #[test]
    fn paged_media_first_left_right_blank_and_named_pages() {
        let html = r#"
            <style>
              @page {
                size: 300pt 400pt;
                margin: 30pt;
                @top-center { content: "Page " counter(page) " of " counter(pages); font-size: 8pt; }
              }
              @page :first {
                @top-center { content: none; }
              }
              @page :left {
                margin-left: 50pt;
                @bottom-left { content: "VERSO-" counter(page); font-size: 8pt; }
              }
              @page :right {
                margin-right: 50pt;
                @bottom-right { content: "RECTO-" counter(page); font-size: 8pt; }
              }
              @page :blank {
                @top-center { content: "BLANK-PAGE"; font-size: 8pt; }
              }
              @page wide {
                size: 500pt 300pt;
                margin: 20pt;
                @top-left { content: "WIDE-MODE"; font-size: 8pt; }
              }
              .chapter2 { break-before: right; }
              .appendix { page: wide; }
            </style>
            <p>Chapter 1 Intro</p>
            <section class="chapter2"><p>Chapter 2 Recto</p></section>
            <section class="appendix"><p>Wide Appendix</p></section>
            <p>Back to Portrait</p>
        "#;

        let layout = layout_html(html, 10).unwrap();
        // Page 1 (recto, :first): Chapter 1 Intro
        // Page 2 (verso, :blank): inserted because Chapter 2 has `break-before: right`!
        // Page 3 (recto): Chapter 2 Recto
        // Page 4 (verso, named `wide`): Wide Appendix (500x300pt)
        // Page 5 (recto, default): Back to Portrait (300x400pt)
        assert_eq!(layout.pages.len(), 5);

        // Page 1 (:first): @top-center suppressed, @bottom-right has RECTO-1.
        assert!(!page_text(&layout.pages[0]).contains("Page 1 of 5"));
        assert!(page_text(&layout.pages[0]).contains("RECTO-1"));

        // Page 2 (:blank + :left): marked blank, renders BLANK-PAGE and VERSO-2.
        assert!(layout.pages[1].is_blank);
        assert!(page_text(&layout.pages[1]).contains("BLANK-PAGE"));
        assert!(page_text(&layout.pages[1]).contains("VERSO-2"));

        // Page 3 (:right): Chapter 2 Recto, Page 3 of 5.
        assert!(page_text(&layout.pages[2]).contains("Chapter 2 Recto"));
        assert!(page_text(&layout.pages[2]).contains("Page 3 of 5"));
        assert!(page_text(&layout.pages[2]).contains("RECTO-3"));

        // Page 4 (named `wide`): 500x300pt with WIDE-MODE header.
        assert_eq!(layout.pages[3].page_name.as_deref(), Some("wide"));
        assert!((layout.pages[3].style.size.width.raw() - 500.0).abs() < 0.01);
        assert!((layout.pages[3].style.size.height.raw() - 300.0).abs() < 0.01);
        assert!(page_text(&layout.pages[3]).contains("WIDE-MODE"));
        assert!(page_text(&layout.pages[3]).contains("Wide Appendix"));

        // Page 5 (back to unnamed portrait): 300x400pt.
        assert_eq!(layout.pages[4].page_name, None);
        assert!((layout.pages[4].style.size.width.raw() - 300.0).abs() < 0.01);
        assert!(page_text(&layout.pages[4]).contains("Back to Portrait"));
    }

    #[test]
    fn paged_media_running_elements_string_set_policies_and_counters() {
        let html = r#"
            <style>
              @page {
                size: 320pt 260pt;
                margin: 40pt 24pt 40pt 24pt;
                @top-left { content: "FIRST:" string(sec, first); font-size: 8pt; }
                @top-right { content: "LAST:" string(sec, last); font-size: 8pt; }
                @bottom-left { content: element(brand-hdr, first); }
                @bottom-center { content: "EXC:" string(sec, first-except); font-size: 8pt; }
                @bottom-right { content: counter(page, lower-roman) "/" counter(pages); font-size: 8pt; }
              }
              .running-brand { position: running(brand-hdr); font-size: 8pt; font-weight: 700; }
              h2 { string-set: sec content(text); margin: 0 0 6pt 0; font-size: 11pt; }
              .pbreak { break-before: always; }
              .reset-num { break-before: always; counter-reset: page 1; }
            </style>
            <div class="running-brand">ACME-CORP</div>
            <h2>Alpha</h2>
            <p>Body A</p>
            <h2>Beta</h2>
            <p>Body B</p>
            <div class="pbreak"><p>Continuation page with no heading</p></div>
            <div class="reset-num"><h2>Gamma</h2><p>Reset page</p></div>
        "#;

        let layout = layout_html(html, 10).unwrap();
        assert_eq!(layout.pages.len(), 3);

        // Page 1 has both Alpha and Beta:
        // - `first` -> Alpha, `last` -> Beta, `first-except` -> "" (empty!)
        // - `ACME-CORP` must appear ONLY in the bottom margin (y >= 220pt), NOT in body flow!
        let p1 = &layout.pages[0];
        let p1_txt = page_text(p1);
        assert!(p1_txt.contains("FIRST:Alpha"), "p1={p1_txt}");
        assert!(p1_txt.contains("LAST:Beta"), "p1={p1_txt}");
        assert!(!p1_txt.contains("EXC:Alpha") && !p1_txt.contains("EXC:Beta"));
        assert!(
            p1_txt.contains("i/3"),
            "expected lower-roman page 1 of 3, p1={p1_txt}"
        );
        let brand_rect = find_text_rect(p1, "ACME-CORP").unwrap();
        assert!(
            brand_rect.y.raw() >= 220.0,
            "running element should render in bottom margin (y={}), not body",
            brand_rect.y.raw()
        );
        assert_eq!(p1_txt.matches("ACME-CORP").count(), 1);

        // Page 2 has NO heading: carries over `Beta` for first, last, AND first-except!
        let p2_txt = page_text(&layout.pages[1]);
        assert!(p2_txt.contains("FIRST:Beta"), "p2={p2_txt}");
        assert!(p2_txt.contains("LAST:Beta"), "p2={p2_txt}");
        assert!(p2_txt.contains("EXC:Beta"), "p2={p2_txt}");
        assert!(p2_txt.contains("ii/3"), "p2={p2_txt}");
        assert!(
            p2_txt.contains("ACME-CORP"),
            "running element should persist onto page 2"
        );

        // Page 3 has `counter-reset: page 1` and heading Gamma.
        let p3_txt = page_text(&layout.pages[2]);
        assert!(p3_txt.contains("FIRST:Gamma"), "p3={p3_txt}");
        assert!(
            p3_txt.contains("i/3"),
            "expected counter-reset: page 1 -> i/3, p3={p3_txt}"
        );
    }

    #[test]
    fn paged_media_links_anchors_and_bookmarks() {
        let html = r##"
            <head><title>Spec Book</title></head>
            <style>
              @page { size: 320pt 260pt; margin: 24pt; }
              .ch2 { break-before: always; }
              .closed-sec { bookmark-state: closed; }
              .skip-bm { bookmark-level: none; }
              .custom-bm { bookmark-label: "Part: " content(text); }
            </style>
            <h1 id="intro">Introduction</h1>
            <p>Jump to <a href="#ch2-sec">Chapter Two</a> or visit <a href="https://example.org/docs">Charta Docs</a>.</p>
            <h2 class="skip-bm">Not In Outline</h2>
            <div class="ch2">
              <h1 id="ch2-sec" class="custom-bm closed-sec">Architecture</h1>
              <h3>Pagination Engine</h3>
            </div>
        "##;

        let layout = layout_html(html, 10).unwrap();
        assert_eq!(layout.pages.len(), 2);
        assert_eq!(layout.title.as_deref(), Some("Spec Book"));

        // Anchors recorded on exact pages.
        assert!(
            layout
                .anchors
                .iter()
                .any(|a| a.name == "intro" && a.page_index == 0)
        );
        assert!(
            layout
                .anchors
                .iter()
                .any(|a| a.name == "ch2-sec" && a.page_index == 1)
        );

        // Page 1 has both an internal link to page 2 (#ch2-sec) and an external URI link.
        let links = &layout.pages[0].links;
        assert_eq!(links.len(), 2, "expected 2 links on page 1, got {links:?}");
        assert!(links.iter().any(|l| matches!(
            &l.target,
            LinkTarget::Internal { page_index: 1, anchor: Some(a), .. } if a == "ch2-sec"
        )));
        assert!(links.iter().any(|l| matches!(
            &l.target,
            LinkTarget::Uri(u) if u == "https://example.org/docs"
        )));

        // Bookmarks: Introduction (L1, p0, open), Part: Architecture (L1, p1, closed), Pagination Engine (L3, p1, open).
        assert_eq!(layout.bookmarks.len(), 3, "got {:?}", layout.bookmarks);
        assert_eq!(layout.bookmarks[0].title, "Introduction");
        assert_eq!(layout.bookmarks[0].level, 1);
        assert_eq!(layout.bookmarks[0].page_index, 0);
        assert!(layout.bookmarks[0].open);

        assert_eq!(layout.bookmarks[1].title, "Part: Architecture");
        assert_eq!(layout.bookmarks[1].level, 1);
        assert_eq!(layout.bookmarks[1].page_index, 1);
        assert!(!layout.bookmarks[1].open);

        assert_eq!(layout.bookmarks[2].title, "Pagination Engine");
        assert_eq!(layout.bookmarks[2].level, 3);
        assert_eq!(layout.bookmarks[2].page_index, 1);
    }

    #[test]
    fn typography_white_space_overflow_wrap_word_break_text_indent_and_decorations() {
        let html = r#"
            <style>
              @page { size: 200pt 400pt; margin: 20pt; }
              body { margin: 0; font-size: 10pt; line-height: 1.4; }
              .nowrap { white-space: nowrap; }
              .preline { white-space: pre-line; }
              .wrapword { width: 80pt; overflow-wrap: break-word; }
              .breakall { width: 80pt; word-break: break-all; }
              .indented { width: 140pt; text-indent: 24pt; }
              .dec { text-decoration: underline #dc2626; }
              .dec .inner { color: #2563eb; text-decoration: line-through; }
            </style>
            <p class="nowrap">A very long single line of text that must not wrap despite exceeding container width</p>
            <p class="preline">Alpha
Beta</p>
            <p class="wrapword">SupercalifragilisticexpialidociousToken</p>
            <p class="breakall">AnotherExtremelyLongUnbrokenIdentifier</p>
            <p class="indented">First line starts indented while the second wrapped line returns to the left edge.</p>
            <p class="dec">Underlined <span class="inner">and struck</span></p>
        "#;

        let layout = layout_html(html, 5).unwrap();
        assert_eq!(layout.pages.len(), 1);
        let lines: Vec<&Fragment> = layout.pages[0]
            .fragments
            .iter()
            .filter(|f| matches!(f.kind, FragmentKind::TextLine { .. }))
            .collect();

        // 1. `white-space: nowrap` keeps the whole sentence on 1 line.
        let nowrap_lines: Vec<_> = lines
            .iter()
            .filter(|f| match &f.kind {
                FragmentKind::TextLine { runs, .. } => {
                    let s: String = runs.iter().map(|r| r.text.as_str()).collect();
                    s.contains("A very long") || s.contains("container width")
                }
                _ => false,
            })
            .collect();
        assert_eq!(nowrap_lines.len(), 1, "nowrap must stay on 1 line");

        // 2. `white-space: pre-line` preserves the newline between Alpha and Beta.
        let alpha_y = find_text_rect(&layout.pages[0], "Alpha").unwrap().y.raw();
        let beta_y = find_text_rect(&layout.pages[0], "Beta").unwrap().y.raw();
        assert!(beta_y > alpha_y + 5.0, "pre-line must break on newline");

        // 3. `overflow-wrap: break-word` and `word-break: break-all` split unbroken words.
        let full_text = page_text(&layout.pages[0]);
        assert!(
            !full_text.contains("SupercalifragilisticexpialidociousToken"),
            "overflow-wrap: break-word must break unbroken word across lines:\n{full_text}"
        );
        assert!(
            full_text
                .replace('\n', "")
                .contains("SupercalifragilisticexpialidociousToken"),
            "all characters of wrapped word must be preserved:\n{full_text}"
        );
        assert!(
            !full_text.contains("AnotherExtremelyLongUnbrokenIdentifier"),
            "word-break: break-all must break unbroken word across lines:\n{full_text}"
        );
        assert!(
            full_text
                .replace('\n', "")
                .contains("AnotherExtremelyLongUnbrokenIdentifier"),
            "all characters of break-all word must be preserved:\n{full_text}"
        );

        // 4. `text-indent: 24pt` indents first line only.
        let first_indented = lines
            .iter()
            .find_map(|f| match &f.kind {
                FragmentKind::TextLine { runs, .. }
                    if runs.iter().any(|r| r.text.contains("First line")) =>
                {
                    Some(runs[0].x_offset.raw())
                }
                _ => None,
            })
            .unwrap();
        assert!(
            first_indented >= 23.0,
            "expected first line x_offset >= 24pt, got {first_indented}"
        );

        // 5. Propagating `text-decoration`: inner span keeps ancestor red underline + own blue line-through!
        let inner_run = layout.pages[0]
            .fragments
            .iter()
            .find_map(|f| match &f.kind {
                FragmentKind::TextLine { runs, .. } => {
                    runs.iter().find(|r| r.text.contains("and struck"))
                }
                _ => None,
            })
            .expect("expected inner decorated run");
        let ul = inner_run
            .decorations
            .underline
            .expect("expected propagated underline");
        assert_eq!(ul.color, Color::rgb(220, 38, 38));
        let lt = inner_run
            .decorations
            .line_through
            .expect("expected own line-through");
        assert_eq!(lt.color, Color::rgb(37, 99, 235));
    }

    #[test]
    fn lists_pseudo_elements_visibility_overflow_opacity_and_transforms() {
        let html = r#"
            <style>
              @page { size: 300pt 400pt; margin: 20pt; }
              body { margin: 0; font-size: 10pt; line-height: 1.4; counter-reset: item; }
              .counted { counter-increment: item; }
              .counted::before { content: counter(item) ". [" attr(data-k) "] "; }
              .counted::after { content: " (end)"; }
              .clipped { height: 24pt; overflow: hidden; border: 1pt solid #000; }
              .ghost { visibility: hidden; height: 20pt; }
              .ghost .peek { visibility: visible; }
              .fx { opacity: 0.5; transform: rotate(10deg); background: #eee; padding: 4pt; }
              ol.alpha { list-style-type: lower-alpha; list-style-position: outside; }
              ul.none { list-style-type: none; }
            </style>
            <div class="counted" data-k="A">First</div>
            <div class="counted" data-k="B">Second</div>
            <div class="clipped"><p>Line 1<br>Line 2<br>Line 3<br>Line 4</p></div>
            <div class="ghost">Hidden text <span class="peek">Visible text</span></div>
            <div class="after-ghost">After ghost</div>
            <div class="fx">Transformed card</div>
            <ol class="alpha" start="3"><li>Item C</li><li value="5">Item E</li></ol>
            <ul class="none"><li>Plain</li></ul>
        "#;

        let layout = layout_html(html, 5).unwrap();
        assert_eq!(layout.pages.len(), 1);
        let page = &layout.pages[0];
        let text = page_text(page);

        // `::before` with counters + `attr()`, and `::after`
        assert!(text.contains("1. [A] First (end)"), "got:\n{text}");
        assert!(text.contains("2. [B] Second (end)"), "got:\n{text}");

        // Ordered list with `start="3"`, `lower-alpha`, and `<li value="5">` -> `c.` and `e.`
        assert!(
            text.contains("c."),
            "expected lower-alpha marker c. in:\n{text}"
        );
        assert!(
            text.contains("e."),
            "expected lower-alpha marker e. in:\n{text}"
        );

        // `overflow: hidden` + `height: 24pt` emits PushClip/PopClip and clamps box height
        let clip_push = page
            .fragments
            .iter()
            .filter(|f| matches!(f.kind, FragmentKind::PushClip { .. }))
            .count();
        let clip_pop = page
            .fragments
            .iter()
            .filter(|f| matches!(f.kind, FragmentKind::PopClip))
            .count();
        assert_eq!(clip_push, clip_pop);
        assert!(clip_push >= 1);

        // `visibility: hidden` hides parent run while keeping child `visibility: visible` visible
        let mut saw_hidden = false;
        let mut saw_visible_child = false;
        for frag in &page.fragments {
            if let FragmentKind::TextLine { runs, .. } = &frag.kind {
                for run in runs {
                    if run.text.contains("Hidden text") {
                        assert!(!run.visible, "hidden text must have visible=false");
                        saw_hidden = true;
                    }
                    if run.text.contains("Visible text") {
                        assert!(run.visible, "visible child must have visible=true");
                        saw_visible_child = true;
                    }
                }
            }
        }
        assert!(saw_hidden && saw_visible_child);

        // Balanced `PushOpacity`/`PopOpacity` and `PushTransform`/`PopTransform`
        let op_push = page
            .fragments
            .iter()
            .filter(|f| matches!(f.kind, FragmentKind::PushOpacity(_)))
            .count();
        let op_pop = page
            .fragments
            .iter()
            .filter(|f| matches!(f.kind, FragmentKind::PopOpacity))
            .count();
        assert_eq!(op_push, op_pop);
        assert_eq!(op_push, 1);

        let tf_push = page
            .fragments
            .iter()
            .filter(|f| matches!(f.kind, FragmentKind::PushTransform(_)))
            .count();
        let tf_pop = page
            .fragments
            .iter()
            .filter(|f| matches!(f.kind, FragmentKind::PopTransform))
            .count();
        assert_eq!(tf_push, tf_pop);
        assert_eq!(tf_push, 1);
    }

    #[test]
    fn positioning_relative_absolute_fixed_and_z_index_stacking() {
        let html = r#"
            <style>
              @page { size: 300pt 200pt; margin: 20pt; }
              body { margin: 0; font-size: 10pt; line-height: 1.4; }
              .wm { position: fixed; top: 0; left: 0; z-index: -1; }
              .rel { position: relative; top: 10pt; left: 12pt; height: 40pt; background: #e2e8f0; }
              .badge { position: absolute; top: 4pt; right: 6pt; width: 60pt; z-index: 5; background: #fee2e2; }
              .ctx-low { position: relative; z-index: 1; height: 20pt; }
              .ctx-low-child { position: absolute; top: 0; left: 0; z-index: 999; }
              .ctx-high { position: relative; z-index: 2; height: 20pt; }
              .next-page { break-before: always; }
            </style>
            <div class="wm">WATERMARK</div>
            <div class="rel">RelativeBox<div class="badge">Badge</div></div>
            <div class="ctx-low"><div class="ctx-low-child">LowChild</div></div>
            <div class="ctx-high">HighSibling</div>
            <div class="next-page">PageTwo</div>
        "#;

        let layout = layout_html(html, 5).unwrap();
        assert_eq!(layout.pages.len(), 2);

        let p1 = &layout.pages[0];
        let p2 = &layout.pages[1];

        // Find paint order indices of text lines on Page 1.
        let find_line = |page: &PageFragment, needle: &str| {
            page.fragments
                .iter()
                .enumerate()
                .find(|(_, f)| {
                    matches!(&f.kind, FragmentKind::TextLine { runs, .. } if runs.iter().any(|r| r.text.contains(needle)))
                })
                .map(|(i, f)| (i, f.rect))
        };

        let (wm_idx, _) = find_line(p1, "WATERMARK").expect("watermark on p1");
        let (rel_idx, rel_rect) = find_line(p1, "RelativeBox").expect("rel text on p1");
        let (badge_idx, badge_rect) = find_line(p1, "Badge").expect("badge on p1");
        let (low_idx, _) = find_line(p1, "LowChild").expect("low stacking child on p1");
        let (high_idx, _) = find_line(p1, "HighSibling").expect("high stacking sibling on p1");

        // Watermark (`z-index: -1`) paints BEFORE normal-flow RelativeBox!
        assert!(
            wm_idx < rel_idx,
            "negative z-index must paint behind normal flow"
        );
        // Badge (`position: absolute; z-index: 5`) paints AFTER normal-flow RelativeBox!
        assert!(
            badge_idx > rel_idx,
            "positive z-index must paint above normal flow"
        );
        // Stacking context isolation: LowChild (inside z-index: 1, child z: 999) paints BEFORE HighSibling (z-index: 2)!
        assert!(
            low_idx < high_idx,
            "child z-index 999 inside z-index 1 context must stay behind z-index 2 sibling"
        );

        // RelativeBox shifted by (left: 12pt, top: 10pt) from page margin (20, 20) -> (32, 30).
        assert!(
            (rel_rect.x.raw() - 32.0).abs() < 0.5,
            "rel x={}",
            rel_rect.x.raw()
        );
        assert!(
            (rel_rect.y.raw() - 30.0).abs() < 0.5,
            "rel y={}",
            rel_rect.y.raw()
        );

        // Badge (`top: 4pt; right: 6pt; width: 60pt`) inside `.rel` (shifted padding box x=32, w=260, y=30):
        // x = 32 + 260 - 6 - 60 = 226, y = 30 + 4 = 34!
        assert!(
            (badge_rect.x.raw() - 226.0).abs() < 1.0,
            "badge x={}",
            badge_rect.x.raw()
        );
        assert!(
            (badge_rect.y.raw() - 34.0).abs() < 1.0,
            "badge y={}",
            badge_rect.y.raw()
        );

        // Fixed watermark ALSO repeats on Page 2 behind PageTwo!
        let (page2_wm_idx, _) = find_line(p2, "WATERMARK").expect("watermark must repeat on p2");
        let (p2_idx, _) = find_line(p2, "PageTwo").expect("PageTwo on p2");
        assert!(
            page2_wm_idx < p2_idx,
            "fixed z-index:-1 watermark must paint behind p2 text"
        );
    }

    #[test]
    fn floats_left_right_text_wrapping_and_clear() {
        let html = r#"
            <style>
              @page { size: 300pt 400pt; margin: 20pt; }
              body { margin: 0; font-size: 10pt; line-height: 1.4; }
              .fl { float: left; width: 90pt; height: 40pt; margin-right: 10pt; background: #dbeafe; }
              .clr { clear: left; }
            </style>
            <div class="fl">FloatBox</div>
            <p>Alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma tau upsilon phi chi psi omega extra words to force multiple wrapped lines past the float bottom.</p>
            <div class="clr">ClearedAfter</div>
        "#;

        let layout = layout_html(html, 5).unwrap();
        assert_eq!(layout.pages.len(), 1);
        let page = &layout.pages[0];

        // Page margin left = 20pt, content width = 260pt.
        // Float occupies x=[20..120], y=[20..60].
        // Lines alongside the float must start at x ≈ 120pt with width ≈ 160pt;
        // lines below y = 60pt must return to x ≈ 20pt with full width ≈ 260pt!
        let para_lines: Vec<Rect> = page
            .fragments
            .iter()
            .filter_map(|f| match &f.kind {
                FragmentKind::TextLine { runs, .. }
                    if runs.iter().any(|r| {
                        !r.text.contains("FloatBox") && !r.text.contains("ClearedAfter")
                    }) =>
                {
                    Some(f.rect)
                }
                _ => None,
            })
            .collect();

        assert!(
            para_lines.len() >= 4,
            "expected >= 4 wrapped lines, got {}",
            para_lines.len()
        );
        // First line must be narrowed beside the left float.
        assert!(
            (para_lines[0].x.raw() - 120.0).abs() < 1.0,
            "expected first line x ~120pt beside float, got {}",
            para_lines[0].x.raw()
        );
        assert!(
            (para_lines[0].width.raw() - 160.0).abs() < 1.0,
            "expected first line width ~160pt beside float, got {}",
            para_lines[0].width.raw()
        );
        // Last line (below float bottom) must expand back to full width at x = 20pt!
        let last = para_lines.last().unwrap();
        assert!(
            (last.x.raw() - 20.0).abs() < 1.0,
            "expected line below float to return to x=20pt, got {}",
            last.x.raw()
        );
        assert!(
            (last.width.raw() - 260.0).abs() < 1.0,
            "expected line below float to expand to full 260pt width, got {}",
            last.width.raw()
        );

        // Also test `clear: left` on a short paragraph that ends above the float bottom!
        let html_clear = r#"
            <style>
              @page { size: 300pt 400pt; margin: 20pt; }
              body { margin: 0; font-size: 10pt; line-height: 1.4; }
              .fl { float: left; width: 80pt; height: 70pt; background: #dbeafe; }
              .clr { clear: left; }
            </style>
            <div class="fl">TallFloat</div>
            <p>Short</p>
            <div class="clr">BelowFloat</div>
        "#;
        let layout2 = layout_html(html_clear, 5).unwrap();
        let below_y = layout2.pages[0]
            .fragments
            .iter()
            .find_map(|f| match &f.kind {
                FragmentKind::TextLine { runs, .. }
                    if runs.iter().any(|r| r.text.contains("BelowFloat")) =>
                {
                    Some(f.rect.y.raw())
                }
                _ => None,
            })
            .expect("expected BelowFloat line");
        // Float starts at y=20pt with height 70pt -> bottom at 90pt.
        assert!(
            below_y >= 89.5,
            "expected clear:left element at y >= 90pt, got {below_y}"
        );
    }

    #[test]
    fn book_toc_target_counter_and_leader() {
        let html = r##"
            <style>
              @page { size: 300pt 200pt; margin: 20pt; }
              body { margin: 0; font-size: 10pt; line-height: 1.5; }
              .toc { list-style: none; padding: 0; margin: 0; }
              .toc a::after { content: leader('.') target-counter(attr(href), page); }
              .chapter { break-before: always; }
            </style>
            <h1>Contents</h1>
            <ul class="toc">
              <li><a href="#ch1">Introduction</a></li>
              <li><a href="#ch2">Architecture</a></li>
            </ul>
            <h2 id="ch1" class="chapter">Introduction</h2>
            <p>Chapter 1 body.</p>
            <h2 id="ch2" class="chapter">Architecture</h2>
            <p>Chapter 2 body.</p>
        "##;

        let layout = layout_html(html, 10).unwrap();
        assert_eq!(layout.pages.len(), 3);

        let toc_page = &layout.pages[0];
        let toc_text = page_text(toc_page);
        assert!(
            toc_text.contains("Introduction") && toc_text.contains('2'),
            "expected ToC entry for Introduction on page 2, got:\n{toc_text}"
        );
        assert!(
            toc_text.contains("Architecture") && toc_text.contains('3'),
            "expected ToC entry for Architecture on page 3, got:\n{toc_text}"
        );
        assert!(
            toc_text.contains("..."),
            "expected expanded leader dots in ToC, got:\n{toc_text}"
        );

        // Verify page number run is flush-right near content width (260pt).
        let intro_line = toc_page
            .fragments
            .iter()
            .find(|f| {
                matches!(&f.kind, FragmentKind::TextLine { runs, .. } if runs.iter().any(|r| r.text.contains("Introduction")))
            })
            .expect("expected Introduction ToC line");
        if let FragmentKind::TextLine { runs, .. } = &intro_line.kind {
            let page_num_run = runs
                .iter()
                .rev()
                .find(|r| r.text.trim() == "2")
                .expect("expected trailing page number run '2'");
            let right_edge = page_num_run.x_offset.raw() + page_num_run.advance.raw();
            assert!(
                (right_edge - intro_line.rect.width.raw()).abs() < 2.0,
                "expected page number flush-right (~{}pt), got {right_edge}",
                intro_line.rect.width.raw()
            );
        }

        // Verify clickable internal PDF links were extracted for both ToC entries!
        assert!(
            toc_page.links.iter().any(|l| matches!(
                &l.target,
                LinkTarget::Internal { page_index: 1, anchor: Some(a), .. } if a == "ch1"
            )),
            "expected clickable internal link to #ch1 on page 2"
        );
        assert!(
            toc_page.links.iter().any(|l| matches!(
                &l.target,
                LinkTarget::Internal { page_index: 2, anchor: Some(a), .. } if a == "ch2"
            )),
            "expected clickable internal link to #ch2 on page 3"
        );
    }

    #[test]
    fn book_footnotes_area_reservation_pagination_and_counters() {
        let html = r#"
            <style>
              @page {
                size: 300pt 180pt;
                margin: 20pt;
                counter-reset: footnote;
                @footnote {
                  border-top: 1pt solid #333;
                  padding-top: 4pt;
                  margin-top: 6pt;
                }
              }
              body { margin: 0; font-size: 10pt; line-height: 1.5; }
              p { margin: 0; }
              .fn { float: footnote; }
            </style>
            <p>Line one with citation<span class="fn">First footnote body text.</span><br>
            Line two normal.<br>
            Line three normal.<br>
            Line four normal.<br>
            Line five normal.<br>
            Line six normal.<br>
            Line seven with second note<span class="fn">Second footnote pushed to next page if tight.</span></p>
        "#;

        let layout = layout_html(html, 10).unwrap();
        assert!(
            layout.pages.len() >= 2,
            "expected footnote reservation to paginate into >= 2 pages, got {}",
            layout.pages.len()
        );

        // Page 1 must contain BOTH the call "1" AND "1. First footnote body text."
        let p1 = &layout.pages[0];
        let p1_text = page_text(p1);
        assert!(
            p1_text.contains("Line one with citation"),
            "p1 missing body text:\n{p1_text}"
        );
        assert!(
            p1_text.contains("1. First footnote body text."),
            "p1 missing footnote body:\n{p1_text}"
        );

        // Verify the `@footnote` separator box sits BELOW all body lines on Page 1 (no overlap!).
        let fn_box = p1
            .fragments
            .iter()
            .find(|f| matches!(f.kind, FragmentKind::Box { borders, .. } if borders.top.width.raw() > 0.0))
            .expect("expected @footnote area box with top border on p1");
        let last_body_bottom = p1
            .fragments
            .iter()
            .filter_map(|f| match &f.kind {
                FragmentKind::TextLine { runs, .. }
                    if runs.iter().any(|r| r.text.contains("Line ")) =>
                {
                    Some(f.rect.y.raw() + f.rect.height.raw())
                }
                _ => None,
            })
            .fold(0.0_f32, f32::max);
        assert!(
            last_body_bottom <= fn_box.rect.y.raw() + 0.5,
            "body text bottom ({last_body_bottom}) overlapped @footnote box top ({})",
            fn_box.rect.y.raw()
        );

        // Page 2 has `@page { counter-reset: footnote }` so the second footnote resets to "1." on Page 2!
        let p2_text = page_text(&layout.pages[1]);
        assert!(
            p2_text.contains("Line seven with second note")
                && p2_text.contains("1. Second footnote pushed to next page if tight."),
            "expected line 7 and its reset-to-1 footnote together on page 2, got:\n{p2_text}"
        );
    }
}
