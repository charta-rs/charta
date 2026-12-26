//! # Charta
//!
//! Pure-Rust, fragmentation-first HTML+CSS Paged Media to PDF engine.

mod document;
mod profile;

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use charta_css::parser::{extract_import_urls, media_query_matches_print, parse_stylesheet_into};
use charta_css::{PageStyle, StyleTree, Stylesheet, resolve_styles};
use charta_dom::{Document as DomDoc, DomError, StyleSource};
use charta_layout::{
    DEFAULT_MAX_NESTING_DEPTH, DocumentMetadata, FontContext, LayoutDocument, LayoutError,
    layout_document_profiled_with_resources,
};
use charta_paint::paint_document;
use charta_pdf_backend::{PdfDocumentMetadata, PdfError, emit_pdf_with_metadata};
#[cfg(feature = "parallel")]
use rayon::prelude::*;
use thiserror::Error;

pub use charta_css::{ComputedStyle, Edges, PageSize};
pub use charta_dom::Document as DomDocument;
pub use charta_layout::{
    ArtifactKind, BookmarkItem, DocumentMetadata as PdfMetadata, FontContext as Fonts, FragmentTag,
    LayoutTimings, ListNumbering, MemoryResourceLoader, NamedAnchor, Rect, ResourceKind,
    ResourceLoader, StructNode, StructNodeId, StructRole, StructTree, TableHeaderScope,
    TextDirection,
};
pub use charta_pdf_backend::PdfStandard as Conformance;
pub use charta_pdf_backend::{AttachmentRelationship, PdfAttachment, PdfDateTime, PdfStandard};
pub use document::{Document, OverlayMode, PageInfo};
pub use profile::RenderProfile;

/// Hard resource budgets protecting multi-tenant servers from untrusted input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceLimits {
    pub max_dom_nodes: usize,
    pub max_pages: usize,
    pub max_nesting_depth: usize,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            max_dom_nodes: DomDoc::DEFAULT_MAX_NODES,
            max_pages: 5_000,
            max_nesting_depth: DEFAULT_MAX_NESTING_DEPTH,
        }
    }
}

/// Configuration for a single render invocation.
#[derive(Clone, Default)]
pub struct RenderOptions {
    pub default_page: PageStyle,
    pub limits: ResourceLimits,
    /// Optional base directory used to resolve relative local `<img src="...">`,
    /// `<link rel="stylesheet" href="...">`, `@import`, `@font-face`, and `<link rel="attachment">`
    /// paths. Defaults to `None` (disabling filesystem loading for untrusted HTML).
    pub base_dir: Option<PathBuf>,
    /// Optional safe, opt-in virtual [`ResourceLoader`] queried before `base_dir` for
    /// external stylesheets, `@import`, `@font-face`, images, and `<link rel="attachment">`.
    /// Defaults to `None` (keeping rendering strictly offline).
    pub resource_loader: Option<Arc<dyn ResourceLoader>>,
    /// Additional author CSS stylesheets applied after `<style>` and `<link rel="stylesheet">`
    /// elements in the document.
    pub extra_stylesheets: Vec<String>,
    /// Target PDF conformance / accessibility / archival standard
    /// (`Standard`, `Tagged`, `PdfUa1`, `PdfA2b`, `PdfA2a`, `PdfA3b`, `PdfA3a`,
    /// `PdfA4`, `PdfA4f`, or `PdfA4e`).
    pub pdf_standard: PdfStandard,
    /// Emit XMP `/Metadata` stream even when `pdf_standard` is [`PdfStandard::Standard`].
    pub xmp_metadata: bool,
    /// Explicit PDF/XMP metadata overrides (non-empty fields override values extracted from HTML).
    pub metadata: DocumentMetadata,
    /// Explicit deterministic document creation/modification date (used in PDF/A and XMP;
    /// falls back to `<meta name="dcterms.created">` / `<meta name="creation-date">` or
    /// [`PdfDateTime::EPOCH`] under PDF/A when omitted).
    pub creation_date: Option<PdfDateTime>,
    /// Embedded file attachments (`/EmbeddedFiles` and PDF/A-3 `/AF`, e.g. Factur-X / `ZUGFeRD` XML).
    pub attachments: Vec<PdfAttachment>,
}

impl fmt::Debug for RenderOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RenderOptions")
            .field("default_page", &self.default_page)
            .field("limits", &self.limits)
            .field("base_dir", &self.base_dir)
            .field("has_resource_loader", &self.resource_loader.is_some())
            .field("extra_stylesheets", &self.extra_stylesheets)
            .field("pdf_standard", &self.pdf_standard)
            .field("xmp_metadata", &self.xmp_metadata)
            .field("metadata", &self.metadata)
            .field("creation_date", &self.creation_date)
            .field("attachments", &self.attachments)
            .finish()
    }
}

impl PartialEq for RenderOptions {
    fn eq(&self, other: &Self) -> bool {
        let loaders_eq = match (&self.resource_loader, &other.resource_loader) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        self.default_page == other.default_page
            && self.limits == other.limits
            && self.base_dir == other.base_dir
            && loaders_eq
            && self.extra_stylesheets == other.extra_stylesheets
            && self.pdf_standard == other.pdf_standard
            && self.xmp_metadata == other.xmp_metadata
            && self.metadata == other.metadata
            && self.creation_date == other.creation_date
            && self.attachments == other.attachments
    }
}

/// Top-level error type returned by Charta.
#[derive(Debug, Error)]
pub enum ChartaError {
    #[error(transparent)]
    Dom(#[from] DomError),
    #[error(transparent)]
    Layout(#[from] LayoutError),
    #[error(transparent)]
    Pdf(#[from] PdfError),
}

/// Reusable rendering engine holding shared font & stylesheet caches across jobs.
#[derive(Debug)]
pub struct Engine {
    default_options: RenderOptions,
    font_cx: Mutex<FontContext>,
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine {
    /// Creates a new reusable [`Engine`] with default options and discovered system fonts.
    #[must_use]
    pub fn new() -> Self {
        Self::with_options(RenderOptions::default())
    }

    /// Creates a new [`Engine`] with custom default [`RenderOptions`].
    #[must_use]
    pub fn with_options(default_options: RenderOptions) -> Self {
        Self {
            default_options,
            font_cx: Mutex::new(FontContext::new()),
        }
    }

    /// Creates a new [`Engine`] with OS system font discovery disabled.
    ///
    /// Only explicitly registered fonts and CSS `@font-face` rules will be used, producing
    /// identical, OS-independent PDF output across native servers and `wasm32`.
    #[must_use]
    pub fn new_without_system_fonts() -> Self {
        Self::with_options_without_system_fonts(RenderOptions::default())
    }

    /// Creates a new [`Engine`] with custom [`RenderOptions`] and OS system font discovery disabled.
    #[must_use]
    pub fn with_options_without_system_fonts(default_options: RenderOptions) -> Self {
        Self {
            default_options,
            font_cx: Mutex::new(FontContext::new_without_system_fonts()),
        }
    }

    /// Registers an in-memory OpenType/TrueType/WOFF/WOFF2 font file (`.ttf`, `.otf`, `.ttc`,
    /// `.woff`, `.woff2`) with this engine's font database.
    pub fn register_font(&self, data: Vec<u8>) {
        if let Ok(mut cx) = self.font_cx.lock() {
            cx.register_font(data);
        }
    }

    /// Registers an in-memory font file (`.ttf`, `.otf`, `.ttc`, `.woff`, `.woff2`) under an
    /// optional explicit CSS `font-family` alias name.
    pub fn register_font_with_family(&self, data: Vec<u8>, family_name: Option<&str>) {
        if let Ok(mut cx) = self.font_cx.lock() {
            cx.register_font_with_family(data, family_name);
        }
    }

    /// Parses an HTML document and resolves all `<style>`, `<link rel="stylesheet">`, `@import`,
    /// inline styles, and `@page` rules.
    ///
    /// # Errors
    /// Returns [`ChartaError::Dom`] if parsing exceeds `options.limits.max_dom_nodes`.
    pub fn parse_and_style(
        &self,
        html: &str,
        options: &RenderOptions,
    ) -> Result<(DomDoc, StyleTree), ChartaError> {
        let doc = DomDoc::parse_html_with_max_nodes(html, options.limits.max_dom_nodes)?;
        let stylesheet = load_document_stylesheets(
            &doc,
            options.base_dir.as_deref(),
            options.resource_loader.as_deref(),
            &options.extra_stylesheets,
        );
        let style_tree = resolve_styles(&doc, &stylesheet, options.default_page);
        Ok((doc, style_tree))
    }

    /// Clones a lightweight handle to the engine's shared font database without holding the lock.
    fn clone_font_context(&self) -> FontContext {
        self.font_cx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Parses, styles, and lays out an HTML document into paginated [`LayoutDocument`] fragments.
    ///
    /// # Errors
    /// Returns [`ChartaError`] if parsing or pagination exceeds configured [`ResourceLimits`].
    pub fn layout_html_with(
        &self,
        html: &str,
        options: &RenderOptions,
    ) -> Result<LayoutDocument, ChartaError> {
        let (doc, style_tree) = self.parse_and_style(html, options)?;
        let mut font_cx = self.clone_font_context();
        let (layout, _) = layout_document_profiled_with_resources(
            &doc,
            &style_tree,
            &mut font_cx,
            options.limits.max_pages,
            options.limits.max_nesting_depth,
            options.base_dir.as_deref(),
            options.resource_loader.as_deref(),
            options.pdf_standard.enables_tagging(),
        )?;
        Ok(layout)
    }

    /// Parses, styles, lays out, and paints an HTML document into an inspectable,
    /// sliceable, mergeable [`Document`] using this engine's default options.
    ///
    /// # Errors
    /// Returns [`ChartaError`] if parsing or pagination exceeds configured [`ResourceLimits`].
    pub fn render_document(&self, html: &str) -> Result<Document, ChartaError> {
        self.render_document_with(html, &self.default_options)
    }

    /// Parses, styles, lays out, and paints an HTML document with explicit [`RenderOptions`]
    /// into an inspectable, sliceable, mergeable [`Document`].
    ///
    /// # Errors
    /// Returns [`ChartaError`] if parsing or pagination exceeds configured [`ResourceLimits`].
    pub fn render_document_with(
        &self,
        html: &str,
        options: &RenderOptions,
    ) -> Result<Document, ChartaError> {
        let (doc, style_tree) = self.parse_and_style(html, options)?;
        let mut font_cx = self.clone_font_context();
        let svg_disable_system_fonts = !font_cx.uses_system_fonts();
        let (layout, _) = layout_document_profiled_with_resources(
            &doc,
            &style_tree,
            &mut font_cx,
            options.limits.max_pages,
            options.limits.max_nesting_depth,
            options.base_dir.as_deref(),
            options.resource_loader.as_deref(),
            options.pdf_standard.enables_tagging(),
        )?;
        let display_lists = paint_document(&layout);
        let pdf_metadata =
            build_pdf_document_metadata(&doc, &layout, options, svg_disable_system_fonts);
        Ok(Document::from_parts(&layout, display_lists, pdf_metadata))
    }

    /// Renders an HTML+CSS string into PDF bytes.
    ///
    /// # Errors
    /// Returns [`ChartaError`] if parsing, layout, or PDF serialization fails
    /// or exceeds configured [`ResourceLimits`].
    pub fn render_html(&self, html: &str) -> Result<Vec<u8>, ChartaError> {
        self.render_html_with(html, &self.default_options)
    }

    /// Renders an HTML+CSS string with explicit per-call [`RenderOptions`].
    ///
    /// # Errors
    /// Returns [`ChartaError`] on resource limit or pipeline failure.
    pub fn render_html_with(
        &self,
        html: &str,
        options: &RenderOptions,
    ) -> Result<Vec<u8>, ChartaError> {
        let (pdf_bytes, _) = self.render_html_profiled(html, options)?;
        Ok(pdf_bytes)
    }

    /// Renders an HTML+CSS string with explicit [`RenderOptions`] and returns both
    /// the deterministic PDF bytes and a per-stage [`RenderProfile`].
    ///
    /// # Errors
    /// Returns [`ChartaError`] on resource limit or pipeline failure.
    pub fn render_html_profiled(
        &self,
        html: &str,
        options: &RenderOptions,
    ) -> Result<(Vec<u8>, RenderProfile), ChartaError> {
        let total_start = Stopwatch::start();

        let t_dom = Stopwatch::start();
        let doc = DomDoc::parse_html_with_max_nodes(html, options.limits.max_dom_nodes)?;
        let dom_parse_us = t_dom.elapsed_us();

        let t_css_parse = Stopwatch::start();
        let stylesheet = load_document_stylesheets(
            &doc,
            options.base_dir.as_deref(),
            options.resource_loader.as_deref(),
            &options.extra_stylesheets,
        );
        let css_parse_us = t_css_parse.elapsed_us();

        let t_cascade = Stopwatch::start();
        let style_tree = resolve_styles(&doc, &stylesheet, options.default_page);
        let css_cascade_us = t_cascade.elapsed_us();

        let mut font_cx = self.clone_font_context();
        let svg_disable_system_fonts = !font_cx.uses_system_fonts();
        let (layout, layout_timings) = layout_document_profiled_with_resources(
            &doc,
            &style_tree,
            &mut font_cx,
            options.limits.max_pages,
            options.limits.max_nesting_depth,
            options.base_dir.as_deref(),
            options.resource_loader.as_deref(),
            options.pdf_standard.enables_tagging(),
        )?;

        let t_paint = Stopwatch::start();
        let display_lists = paint_document(&layout);
        let paint_us = t_paint.elapsed_us();

        let t_pdf = Stopwatch::start();
        let metadata =
            build_pdf_document_metadata(&doc, &layout, options, svg_disable_system_fonts);
        let pdf_bytes = emit_pdf_with_metadata(&display_lists, &metadata)?;
        let pdf_emit_us = t_pdf.elapsed_us();

        let profile = RenderProfile {
            dom_parse_us,
            css_parse_us,
            css_cascade_us,
            layout: layout_timings,
            paint_us,
            pdf_emit_us,
            total_us: total_start.elapsed_us(),
            dom_nodes: doc.len(),
            pages: layout.pages.len(),
            pdf_bytes: pdf_bytes.len(),
        };
        Ok((pdf_bytes, profile))
    }

    /// Renders multiple HTML documents (in parallel across Rayon workers when the `parallel`
    /// feature is enabled), merges them in exact input order into a single [`Document`],
    /// and emits one deterministic PDF.
    ///
    /// # Errors
    /// Returns [`ChartaError`] if `htmls` is empty or any document fails rendering or merging.
    pub fn merge_htmls<S: AsRef<str> + Sync>(
        &self,
        htmls: &[S],
        options: &RenderOptions,
    ) -> Result<Vec<u8>, ChartaError> {
        #[cfg(feature = "parallel")]
        let docs: Result<Vec<Document>, ChartaError> = htmls
            .par_iter()
            .map(|html| self.render_document_with(html.as_ref(), options))
            .collect();
        #[cfg(not(feature = "parallel"))]
        let docs: Result<Vec<Document>, ChartaError> = htmls
            .iter()
            .map(|html| self.render_document_with(html.as_ref(), options))
            .collect();
        let docs = docs?;
        let refs: Vec<&Document> = docs.iter().collect();
        Document::merge_to_pdf(&refs)
    }

    /// Renders a batch of HTML documents in parallel across Rayon worker threads
    /// (or sequentially when the `parallel` feature is disabled),
    /// returning each document's PDF bytes (or error) in exact input order.
    #[must_use]
    pub fn render_batch<S: AsRef<str> + Sync>(
        &self,
        htmls: &[S],
        options: &RenderOptions,
    ) -> Vec<Result<Vec<u8>, ChartaError>> {
        #[cfg(feature = "parallel")]
        {
            htmls
                .par_iter()
                .map(|html| self.render_html_with(html.as_ref(), options))
                .collect()
        }
        #[cfg(not(feature = "parallel"))]
        {
            htmls
                .iter()
                .map(|html| self.render_html_with(html.as_ref(), options))
                .collect()
        }
    }
}

fn build_pdf_document_metadata(
    doc: &DomDoc,
    layout: &LayoutDocument,
    options: &RenderOptions,
    svg_disable_system_fonts: bool,
) -> PdfDocumentMetadata {
    let merged_meta = merge_document_metadata(&layout.metadata, &options.metadata);
    let creation_date = options
        .creation_date
        .or_else(|| extract_html_creation_date(doc));
    let mut attachments = load_html_attachments(
        doc,
        options.base_dir.as_deref(),
        options.resource_loader.as_deref(),
    );
    attachments.extend(options.attachments.iter().cloned());
    PdfDocumentMetadata {
        title: merged_meta.title.clone().or_else(|| layout.title.clone()),
        document_metadata: merged_meta,
        standard: options.pdf_standard,
        xmp_metadata: options.xmp_metadata,
        creation_date,
        attachments,
        struct_tree: layout.struct_tree.clone(),
        bookmarks: layout.bookmarks.clone(),
        anchors: layout.anchors.clone(),
        svg_fonts: layout.custom_fonts.clone(),
        svg_disable_system_fonts,
    }
}

fn merge_document_metadata(
    extracted: &DocumentMetadata,
    overrides: &DocumentMetadata,
) -> DocumentMetadata {
    DocumentMetadata {
        title: overrides
            .title
            .as_ref()
            .filter(|s| !s.is_empty())
            .cloned()
            .or_else(|| extracted.title.clone()),
        description: overrides
            .description
            .as_ref()
            .filter(|s| !s.is_empty())
            .cloned()
            .or_else(|| extracted.description.clone()),
        authors: if overrides.authors.is_empty() {
            extracted.authors.clone()
        } else {
            overrides.authors.clone()
        },
        keywords: if overrides.keywords.is_empty() {
            extracted.keywords.clone()
        } else {
            overrides.keywords.clone()
        },
        language: overrides
            .language
            .as_ref()
            .filter(|s| !s.is_empty())
            .cloned()
            .or_else(|| extracted.language.clone()),
        creator: overrides
            .creator
            .as_ref()
            .filter(|s| !s.is_empty())
            .cloned()
            .or_else(|| extracted.creator.clone()),
        text_direction: overrides.text_direction.or(extracted.text_direction),
    }
}

/// Defensive maximum size for a single external CSS stylesheet (16 MiB).
const MAX_STYLESHEET_BYTES: usize = 16 * 1024 * 1024;
/// Defensive maximum size for a single HTML-declared attachment asset (64 MiB).
const MAX_ATTACHMENT_BYTES: usize = 64 * 1024 * 1024;
/// Defensive maximum number of external stylesheets loaded for one document.
const MAX_EXTERNAL_STYLESHEETS: usize = 256;
/// Defensive maximum `@import` recursion depth.
const MAX_IMPORT_DEPTH: usize = 16;

fn load_document_stylesheets(
    doc: &DomDoc,
    base_dir: Option<&Path>,
    resource_loader: Option<&dyn ResourceLoader>,
    extra_stylesheets: &[String],
) -> Stylesheet {
    let mut stylesheet = Stylesheet::default();
    let mut loaded_count = 0usize;
    let mut active_paths: HashSet<PathBuf> = HashSet::new();
    let mut active_urls: HashSet<String> = HashSet::new();

    for source in doc.style_sources() {
        match source {
            StyleSource::Inline { css, media } => {
                if media
                    .as_deref()
                    .is_some_and(|m| !media_query_matches_print(m))
                {
                    continue;
                }
                parse_css_with_imports(
                    &css,
                    base_dir,
                    resource_loader,
                    0,
                    &mut loaded_count,
                    &mut active_paths,
                    &mut active_urls,
                    &mut stylesheet,
                );
            }
            StyleSource::Link { href, media } => {
                if media
                    .as_deref()
                    .is_some_and(|m| !media_query_matches_print(m))
                {
                    continue;
                }
                load_external_css_url(
                    &href,
                    base_dir,
                    resource_loader,
                    0,
                    &mut loaded_count,
                    &mut active_paths,
                    &mut active_urls,
                    &mut stylesheet,
                );
            }
        }
    }

    for css in extra_stylesheets {
        parse_css_with_imports(
            css,
            base_dir,
            resource_loader,
            0,
            &mut loaded_count,
            &mut active_paths,
            &mut active_urls,
            &mut stylesheet,
        );
    }

    stylesheet
}

#[allow(clippy::too_many_arguments)]
fn parse_css_with_imports(
    css: &str,
    current_dir: Option<&Path>,
    resource_loader: Option<&dyn ResourceLoader>,
    depth: usize,
    loaded_count: &mut usize,
    active_paths: &mut HashSet<PathBuf>,
    active_urls: &mut HashSet<String>,
    stylesheet: &mut Stylesheet,
) {
    if depth < MAX_IMPORT_DEPTH {
        for url in extract_import_urls(css) {
            load_external_css_url(
                &url,
                current_dir,
                resource_loader,
                depth + 1,
                loaded_count,
                active_paths,
                active_urls,
                stylesheet,
            );
        }
    }
    parse_stylesheet_into(css, stylesheet);
}

#[allow(clippy::too_many_arguments)]
fn load_external_css_url(
    raw_url: &str,
    base_dir: Option<&Path>,
    resource_loader: Option<&dyn ResourceLoader>,
    depth: usize,
    loaded_count: &mut usize,
    active_paths: &mut HashSet<PathBuf>,
    active_urls: &mut HashSet<String>,
    stylesheet: &mut Stylesheet,
) {
    if *loaded_count >= MAX_EXTERNAL_STYLESHEETS || depth > MAX_IMPORT_DEPTH {
        return;
    }
    let url = raw_url.trim();
    if url.is_empty() {
        return;
    }

    if let Some((bytes, _mime)) = decode_data_uri(url, MAX_STYLESHEET_BYTES) {
        if let Ok(css) = String::from_utf8(bytes) {
            *loaded_count += 1;
            parse_css_with_imports(
                &css,
                base_dir,
                resource_loader,
                depth,
                loaded_count,
                active_paths,
                active_urls,
                stylesheet,
            );
        }
        return;
    }

    if let Some(loader) = resource_loader
        && let Some(bytes) = loader.load(ResourceKind::Stylesheet, url)
        && bytes.len() <= MAX_STYLESHEET_BYTES
    {
        let key = url.to_owned();
        if !active_urls.insert(key.clone()) {
            return;
        }
        if let Ok(css) = String::from_utf8(bytes) {
            *loaded_count += 1;
            parse_css_with_imports(
                &css,
                base_dir,
                resource_loader,
                depth,
                loaded_count,
                active_paths,
                active_urls,
                stylesheet,
            );
        }
        active_urls.remove(&key);
        return;
    }

    let Some((candidate, bytes)) = load_local_asset(url, base_dir, MAX_STYLESHEET_BYTES) else {
        return;
    };
    let canonical = fs::canonicalize(&candidate).unwrap_or_else(|_| candidate.clone());
    if !active_paths.insert(canonical.clone()) {
        return;
    }
    if let Ok(css) = String::from_utf8(bytes) {
        *loaded_count += 1;
        let next_dir = candidate.parent().or(base_dir);
        parse_css_with_imports(
            &css,
            next_dir,
            resource_loader,
            depth,
            loaded_count,
            active_paths,
            active_urls,
            stylesheet,
        );
    }
    active_paths.remove(&canonical);
}

fn load_html_attachments(
    doc: &DomDoc,
    base_dir: Option<&Path>,
    resource_loader: Option<&dyn ResourceLoader>,
) -> Vec<PdfAttachment> {
    let mut out = Vec::new();
    for link in doc.attachment_links() {
        let rel = link
            .relationship
            .as_deref()
            .and_then(AttachmentRelationship::parse)
            .unwrap_or(AttachmentRelationship::Unspecified);

        if let Some((bytes, data_mime)) = decode_data_uri(&link.href, MAX_ATTACHMENT_BYTES) {
            let filename = link
                .filename
                .unwrap_or_else(|| format!("attachment-{}.bin", out.len() + 1));
            let mut att = PdfAttachment::new(filename, bytes).with_relationship(rel);
            if let Some(mime) = link.mime_type.or(data_mime) {
                att = att.with_mime_type(mime);
            }
            if let Some(desc) = link.description {
                att = att.with_description(desc);
            }
            out.push(att);
            continue;
        }

        if let Some(loader) = resource_loader
            && let Some(bytes) = loader.load(ResourceKind::Attachment, link.href.trim())
            && bytes.len() <= MAX_ATTACHMENT_BYTES
        {
            let filename = link.filename.unwrap_or_else(|| {
                let stripped = link.href.split(['?', '#']).next().unwrap_or(&link.href);
                stripped
                    .rsplit(['/', '\\'])
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("attachment.bin")
                    .to_owned()
            });
            let mut att = PdfAttachment::new(filename, bytes).with_relationship(rel);
            if let Some(mime) = link.mime_type {
                att = att.with_mime_type(mime);
            }
            if let Some(desc) = link.description {
                att = att.with_description(desc);
            }
            out.push(att);
            continue;
        }

        if let Some((path, bytes)) = load_local_asset(&link.href, base_dir, MAX_ATTACHMENT_BYTES) {
            let filename = link.filename.unwrap_or_else(|| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("attachment.bin")
                    .to_owned()
            });
            let mut att = PdfAttachment::new(filename, bytes).with_relationship(rel);
            if let Some(mime) = link.mime_type {
                att = att.with_mime_type(mime);
            }
            if let Some(desc) = link.description {
                att = att.with_description(desc);
            }
            out.push(att);
        }
    }
    out
}

fn extract_html_creation_date(doc: &DomDoc) -> Option<PdfDateTime> {
    for id in doc.descendants(doc.root()) {
        let Some(el) = doc.element(id) else {
            continue;
        };
        if el.tag.eq_ignore_ascii_case("meta")
            && let Some(name) = el.attr("name").map(str::trim)
            && (name.eq_ignore_ascii_case("dcterms.created")
                || name.eq_ignore_ascii_case("creation-date")
                || name.eq_ignore_ascii_case("date"))
            && let Some(content) = el.attr("content")
            && let Some(dt) = PdfDateTime::parse_iso8601(content)
        {
            return Some(dt);
        }
    }
    None
}

fn load_local_asset(
    url: &str,
    base_dir: Option<&Path>,
    max_bytes: usize,
) -> Option<(PathBuf, Vec<u8>)> {
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("data:") {
        return None;
    }

    let base = base_dir?;
    let stripped = url.split(['?', '#']).next().unwrap_or(url);
    let clean = stripped.strip_prefix("file://").unwrap_or(stripped);
    if clean.is_empty() {
        return None;
    }
    let candidate = if Path::new(clean).is_absolute() {
        Path::new(clean).to_path_buf()
    } else {
        base.join(clean)
    };

    let metadata = fs::metadata(&candidate).ok()?;
    if !metadata.is_file() || usize::try_from(metadata.len()).unwrap_or(usize::MAX) > max_bytes {
        return None;
    }
    let bytes = fs::read(&candidate).ok()?;
    Some((candidate, bytes))
}

fn decode_data_uri(url: &str, max_bytes: usize) -> Option<(Vec<u8>, Option<String>)> {
    let rest = url.strip_prefix("data:").or_else(|| {
        url.get(..5)
            .filter(|p| p.eq_ignore_ascii_case("data:"))
            .map(|_| &url[5..])
    })?;
    let (meta, payload) = rest.split_once(',')?;
    let is_base64 = meta
        .split(';')
        .any(|part| part.trim().eq_ignore_ascii_case("base64"));
    let mime = meta
        .split(';')
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("base64"))
        .map(ToOwned::to_owned);

    let bytes = if is_base64 {
        let compact: String = payload
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .collect();
        if compact.len() > max_bytes.saturating_mul(2) {
            return None;
        }
        STANDARD
            .decode(compact.as_bytes())
            .or_else(|_| STANDARD_NO_PAD.decode(compact.as_bytes()))
            .ok()?
    } else {
        percent_decode(payload)
    };

    (bytes.len() <= max_bytes).then_some((bytes, mime))
}

fn percent_decode(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

const fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Platform-portable microsecond stopwatch (no-op on `wasm32-unknown-unknown` where
/// `std::time::Instant::now()` is unsupported).
#[derive(Clone, Copy)]
struct Stopwatch {
    #[cfg(not(target_arch = "wasm32"))]
    start: std::time::Instant,
}

impl Stopwatch {
    #[inline]
    fn start() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            start: std::time::Instant::now(),
        }
    }

    #[inline]
    fn elapsed_us(self) -> u64 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            u64::try_from(self.start.elapsed().as_micros()).unwrap_or(u64::MAX)
        }
        #[cfg(target_arch = "wasm32")]
        {
            0
        }
    }
}

/// Convenience one-shot helper for rendering HTML to PDF bytes using a shared default [`Engine`].
///
/// # Errors
/// Returns [`ChartaError`] on failure.
pub fn render(html: &str) -> Result<Vec<u8>, ChartaError> {
    static DEFAULT_ENGINE: OnceLock<Engine> = OnceLock::new();
    DEFAULT_ENGINE.get_or_init(Engine::new).render_html(html)
}

#[cfg(test)]
mod tests {
    use super::*;
    use charta_css::Color;
    use charta_layout::FragmentKind;
    use std::fs;
    use std::path::Path;

    fn assert_valid_pdf(pdf: &[u8], label: &str) {
        assert!(
            pdf.starts_with(b"%PDF-1."),
            "invalid PDF header for {label}"
        );
        assert!(
            pdf.ends_with(b"%%EOF") || pdf.ends_with(b"%%EOF\n"),
            "invalid PDF EOF for {label}"
        );
    }

    #[test]
    fn renders_simple_html_to_deterministic_pdf() {
        let html = "<h1>Charta</h1><p>Pure-Rust HTML to PDF with Parley &amp; Krilla.</p>";
        let pdf1 = render(html).unwrap();
        let pdf2 = render(html).unwrap();

        assert_valid_pdf(&pdf1, "simple html");
        assert_eq!(pdf1, pdf2, "rendered PDF bytes must be deterministic");
        // Embedded subsetted OpenType font dictionary must be present.
        let lossy = String::from_utf8_lossy(&pdf1);
        assert!(
            lossy.contains("/FontDescriptor"),
            "expected embedded font descriptor in krilla PDF"
        );
    }

    #[test]
    fn applies_at_page_size_and_excludes_style_and_hidden_nodes() {
        let html = r#"
            <!DOCTYPE html>
            <html>
              <head>
                <title>Hidden Title</title>
                <style>
                  @page { size: letter landscape; margin: 1in; }
                  h1 { color: #ff0000; font-size: 20pt; }
                  .secret { display: none; }
                </style>
              </head>
              <body>
                <h1>Visible Heading</h1>
                <div class="secret"><p>Should Not Appear</p></div>
              </body>
            </html>
        "#;

        let engine = Engine::new();
        let layout = engine
            .layout_html_with(html, &RenderOptions::default())
            .unwrap();
        assert_eq!(layout.pages.len(), 1);
        assert!((layout.pages[0].style.size.width.raw() - 792.0).abs() < 0.01);
        assert!((layout.pages[0].style.size.height.raw() - 612.0).abs() < 0.01);

        let mut visible_text = String::new();
        let mut saw_red_20pt = false;
        for frag in &layout.pages[0].fragments {
            if let FragmentKind::TextLine { runs, .. } = &frag.kind {
                for run in runs {
                    visible_text.push_str(&run.text);
                    if run.color == Color::rgb(255, 0, 0)
                        && (run.font_size.raw() - 20.0).abs() < 0.01
                    {
                        saw_red_20pt = true;
                    }
                }
            }
        }
        assert!(visible_text.contains("Visible Heading"));
        assert!(!visible_text.contains("Hidden Title"));
        assert!(!visible_text.contains("Should Not Appear"));
        assert!(!visible_text.contains("@page"));
        assert!(saw_red_20pt, "expected red 20pt heading glyph run");

        let pdf = engine.render_html(html).unwrap();
        assert_valid_pdf(&pdf, "letter landscape");
        let lossy = String::from_utf8_lossy(&pdf);
        assert!(
            lossy.contains("/MediaBox[0 0 792 612]") || lossy.contains("/MediaBox [0 0 792 612]"),
            "expected US Letter landscape MediaBox in krilla PDF"
        );
    }

    #[test]
    fn enforces_dom_node_budget_end_to_end() {
        let engine = Engine::new();
        let opts = RenderOptions {
            limits: ResourceLimits {
                max_dom_nodes: 4,
                max_pages: 10,
                ..ResourceLimits::default()
            },
            ..RenderOptions::default()
        };
        let err = engine
            .render_html_with("<div><p>a</p><p>b</p><p>c</p></div>", &opts)
            .unwrap_err();
        assert!(matches!(
            err,
            ChartaError::Dom(DomError::NodeBudgetExceeded { limit: 4 })
        ));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn parses_styles_and_renders_all_benchmark_corpus_files() {
        let corpus_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../benchmarks/corpus");
        if !corpus_dir.exists() {
            return;
        }
        let mut html_files: Vec<_> = fs::read_dir(&corpus_dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|ext| ext == "html"))
            .collect();
        html_files.sort();
        assert_ne!(html_files.len(), 0);

        let engine = Engine::new();
        for path in html_files {
            let html = fs::read_to_string(&path).unwrap();
            let pdf = engine.render_html(&html).unwrap();
            assert_valid_pdf(&pdf, &path.display().to_string());
        }

        // Verify the multi-page financial ledger repeats <thead> on every page and zebra-stripes rows.
        let report_path = corpus_dir.join("02_financial_report.html");
        if report_path.exists() {
            let html = fs::read_to_string(&report_path).unwrap();
            let layout = engine
                .layout_html_with(&html, &RenderOptions::default())
                .unwrap();
            assert!(
                layout.pages.len() >= 50,
                "expected multi-page financial ledger, got {} pages",
                layout.pages.len()
            );
            for idx in [0, 1, layout.pages.len() / 2, layout.pages.len() - 1] {
                let page_text: String = layout.pages[idx]
                    .fragments
                    .iter()
                    .filter_map(|f| match &f.kind {
                        FragmentKind::TextLine { runs, .. } => {
                            Some(runs.iter().map(|r| r.text.as_str()).collect::<String>())
                        }
                        _ => None,
                    })
                    .collect();
                assert!(
                    page_text.contains("Transaction ID"),
                    "financial ledger page {} missing repeated <thead>",
                    idx + 1
                );
                assert!(
                    page_text.contains("FY2026 General Ledger")
                        && page_text.contains("CONFIDENTIAL")
                        && page_text.contains(&format!(
                            "Page {} of {}",
                            idx + 1,
                            layout.pages.len()
                        )),
                    "financial ledger page {} missing @page margin boxes",
                    idx + 1
                );
            }
            // Even rows get zebra background `#f9fafb` via `tbody tr:nth-child(even)`.
            let has_zebra_bg = layout.pages[0].fragments.iter().any(|f| {
                matches!(
                    f.kind,
                    FragmentKind::Box { background, .. }
                    if background == Color::rgb(249, 250, 251)
                )
            });
            assert!(
                has_zebra_bg,
                "expected zebra-striped row background from :nth-child(even)"
            );
        }

        // Verify `03_resume_flex.html` lays out sidebar + main side-by-side via Flexbox.
        let resume_path = corpus_dir.join("03_resume_flex.html");
        if resume_path.exists() {
            let html = fs::read_to_string(&resume_path).unwrap();
            let layout = engine
                .layout_html_with(&html, &RenderOptions::default())
                .unwrap();
            assert_eq!(layout.pages.len(), 1);
            let alex = layout.pages[0]
                .fragments
                .iter()
                .find_map(|f| match &f.kind {
                    FragmentKind::TextLine { runs, .. }
                        if runs.iter().any(|r| r.text.contains("Alex Rivera")) =>
                    {
                        Some(f.rect)
                    }
                    _ => None,
                })
                .unwrap();
            let exp = layout.pages[0]
                .fragments
                .iter()
                .find_map(|f| match &f.kind {
                    FragmentKind::TextLine { runs, .. }
                        if runs.iter().any(|r| r.text.contains("EXPERIENCE")) =>
                    {
                        Some(f.rect)
                    }
                    _ => None,
                })
                .unwrap();
            assert!(
                exp.x.raw() > alex.x.raw() + 150.0,
                "resume Experience column (x={}) should sit to the right of sidebar (x={})",
                exp.x.raw(),
                alex.x.raw()
            );
        }

        // Verify `04_contract_paged.html` suppresses `@top-left`/`@top-right` on `:first`
        // and renders `"Page 1 of ..."` in `@bottom-center` plus heading bookmarks.
        let contract_path = corpus_dir.join("04_contract_paged.html");
        if contract_path.exists() {
            let html = fs::read_to_string(&contract_path).unwrap();
            let layout = engine
                .layout_html_with(&html, &RenderOptions::default())
                .unwrap();
            assert_ne!(layout.pages.len(), 0);
            let p1_text: String = layout.pages[0]
                .fragments
                .iter()
                .filter_map(|f| match &f.kind {
                    FragmentKind::TextLine { runs, .. } => {
                        Some(runs.iter().map(|r| r.text.as_str()).collect::<String>())
                    }
                    _ => None,
                })
                .collect();
            assert!(
                !p1_text.contains("REF: MSA-2026-09"),
                "@page :first must suppress @top-right on page 1"
            );
            let expected_footer = format!("Page 1 of {}", layout.pages.len());
            assert!(
                p1_text.contains(&expected_footer),
                "expected '{expected_footer}' in @bottom-center"
            );
            assert!(
                layout.bookmarks.len() >= 5,
                "expected H1+H2 bookmarks in contract, got {}",
                layout.bookmarks.len()
            );
        }

        // Verify `05_styled_svg_report.html` lays out 3 flex cards side-by-side and embeds the SVG chart.
        let svg_path = corpus_dir.join("05_styled_svg_report.html");
        if svg_path.exists() {
            let html = fs::read_to_string(&svg_path).unwrap();
            let layout = engine
                .layout_html_with(&html, &RenderOptions::default())
                .unwrap();
            assert_eq!(layout.pages.len(), 1);
            let has_svg = layout.pages[0]
                .fragments
                .iter()
                .any(|f| matches!(f.kind, FragmentKind::Image { .. }));
            assert!(
                has_svg,
                "expected inline SVG chart fragment in 05_styled_svg_report.html"
            );
        }
    }

    #[test]
    fn renders_paged_media_book_with_named_pages_running_headers_links_and_bookmarks() {
        let html = r##"<!DOCTYPE html>
            <html>
              <head>
                <title>Charta Technical Manual</title>
                <style>
                  @page {
                    size: A4;
                    margin: 22mm 18mm;
                    @top-left { content: element(doc-header); }
                    @top-right { content: string(chapter); font-size: 8.5pt; color: #475569; }
                    @bottom-center { content: "Page " counter(page) " of " counter(pages); font-size: 8.5pt; }
                  }
                  @page :first {
                    @top-left { content: none; }
                    @top-right { content: none; }
                    @bottom-center { content: none; }
                  }
                  @page landscape {
                    size: A4 landscape;
                    margin: 16mm;
                  }
                  .hdr { position: running(doc-header); font-size: 8.5pt; font-weight: 700; color: #1e3a8a; }
                  h1 { string-set: chapter content(text); }
                  .ch { break-before: always; }
                  .wide { page: landscape; }
                </style>
              </head>
              <body>
                <div class="hdr">CHARTA MANUAL</div>
                <h1 id="cover">Charta Technical Manual</h1>
                <p>Table of Contents: <a href="#sec-layout">Layout Engine</a> | <a href="#sec-wide">Metrics</a> | <a href="https://example.com/charta">Website</a></p>
                <section class="ch">
                  <h1 id="sec-layout">1. Layout Engine</h1>
                  <h2>1.1 Pagination</h2>
                  <p>Fragmentation-first pagination with exact page counters.</p>
                </section>
                <section class="wide">
                  <h1 id="sec-wide">2. Benchmark Matrix</h1>
                  <p>Wide landscape table appendix.</p>
                </section>
              </body>
            </html>"##;

        let engine = Engine::new();
        let pdf1 = engine.render_html(html).unwrap();
        let pdf2 = engine.render_html(html).unwrap();
        assert_valid_pdf(&pdf1, "paged media book");
        assert_eq!(pdf1, pdf2, "paged media PDF must be deterministic");

        let lossy = String::from_utf8_lossy(&pdf1);
        assert!(
            lossy.contains("/Outlines"),
            "expected PDF bookmarks /Outlines"
        );
        assert!(
            lossy.contains("/Subtype /Link") || lossy.contains("/Subtype/Link"),
            "expected clickable PDF link annotations"
        );
        assert!(lossy.contains("https://example.com/charta"));
        assert!(lossy.contains("sec-layout"));
    }

    #[test]
    fn embeds_png_jpeg_and_inline_svg_into_pdf() {
        // Minimal 1x1 PNG and 1x1 JPEG data URIs.
        let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
        let jpeg_b64 = "/9j/4AAQSkZJRgABAQEASABIAAD/2wBDAP//////////////////////////////////////////////////////////////////////////////////////wgALCAABAAEBAREA/8QAFBABAAAAAAAAAAAAAAAAAAAAAP/aAAgBAQABPxA=";
        let html = format!(
            r##"
            <h1>Media Report</h1>
            <img src="data:image/png;base64,{png_b64}" width="64" height="64" />
            <img src="data:image/jpeg;base64,{jpeg_b64}" width="64" height="64" />
            <svg width="160" height="60" viewBox="0 0 160 60" xmlns="http://www.w3.org/2000/svg">
              <rect x="0" y="0" width="160" height="60" fill="#1d4ed8" rx="4" />
              <text x="80" y="36" font-size="14" text-anchor="middle" fill="#ffffff">SVG OK</text>
            </svg>
        "##
        );
        let engine = Engine::new();
        let pdf1 = engine.render_html(&html).unwrap();
        let pdf2 = engine.render_html(&html).unwrap();
        assert_valid_pdf(&pdf1, "media report");
        assert_eq!(pdf1, pdf2, "media PDF output must be deterministic");
        let lossy = String::from_utf8_lossy(&pdf1);
        assert!(lossy.contains("/Subtype /Image") || lossy.contains("/Subtype/Image"));
    }

    #[test]
    fn renders_var_calc_min_max_clamp_end_to_end() {
        let html = r#"
            <!DOCTYPE html>
            <html>
              <head>
                <style>
                  :root {
                    --page-w: 400pt;
                    --margin: 20pt;
                    --gap: 10pt;
                    --brand: #1d4ed8;
                    --card-pad: calc(var(--gap) / 2);
                  }
                  @page {
                    size: var(--page-w) 500pt;
                    margin: var(--margin);
                    @top-left {
                      content: "Design System";
                      color: var(--brand);
                    }
                  }
                  body { margin: 0; font-size: 12pt; }
                  .hero {
                    width: calc(100% - var(--gap) * 2);
                    padding: var(--card-pad);
                    border: 1pt solid var(--brand);
                    box-sizing: border-box;
                  }
                  .row {
                    display: flex;
                    gap: var(--gap);
                  }
                  .col {
                    width: calc(50% - var(--gap) / 2);
                    padding: clamp(4pt, 0.5rem, 8pt);
                    box-sizing: border-box;
                    border: 1pt solid #94a3b8;
                  }
                </style>
              </head>
              <body>
                <div class="hero">Hero Banner</div>
                <div class="row">
                  <div class="col">Left Column</div>
                  <div class="col">Right Column</div>
                </div>
              </body>
            </html>
        "#;

        let engine = Engine::new();
        let layout = engine
            .layout_html_with(html, &RenderOptions::default())
            .unwrap();
        assert_eq!(layout.pages.len(), 1);
        // Content width = 400 - 2*20 = 360pt. Hero width = calc(100% - 20pt) = 340pt.
        let hero_box = layout.pages[0]
            .fragments
            .iter()
            .find(|f| {
                matches!(
                    f.kind,
                    FragmentKind::Box { borders, .. } if borders.top.color == Color::rgb(29, 78, 216)
                )
            })
            .expect("expected hero box fragment");
        assert!(
            (hero_box.rect.width.raw() - 340.0).abs() < 0.5,
            "expected hero width ~340pt, got {}",
            hero_box.rect.width.raw()
        );

        // Two flex columns each `calc(50% - 5pt)` of 360pt = 175pt.
        let col_boxes: Vec<_> = layout.pages[0]
            .fragments
            .iter()
            .filter(|f| {
                matches!(
                    f.kind,
                    FragmentKind::Box { borders, .. } if borders.top.color == Color::rgb(148, 163, 184)
                )
            })
            .collect();
        assert_eq!(col_boxes.len(), 2);
        for cb in &col_boxes {
            assert!(
                (cb.rect.width.raw() - 175.0).abs() < 0.5,
                "expected flex col width ~175pt, got {}",
                cb.rect.width.raw()
            );
        }

        let pdf1 = engine.render_html(html).unwrap();
        let pdf2 = engine.render_html(html).unwrap();
        assert_valid_pdf(&pdf1, "var + calc end-to-end");
        assert_eq!(pdf1, pdf2);
    }

    /// Wraps a raw TrueType/OpenType SFNT binary in a valid WOFF 1.0 container (uncompressed
    /// table storage, which is valid per W3C WOFF 1.0 §5 when `compLength == origLength`).
    fn wrap_sfnt_as_woff1(sfnt: &[u8]) -> Option<Vec<u8>> {
        if sfnt.len() < 12 {
            return None;
        }
        let flavor = &sfnt[0..4];
        if flavor != [0x00, 0x01, 0x00, 0x00] && flavor != b"OTTO" && flavor != b"true" {
            return None;
        }
        let num_tables = u16::from_be_bytes([sfnt[4], sfnt[5]]) as usize;
        if sfnt.len() < 12 + num_tables * 16 {
            return None;
        }

        let mut table_entries = Vec::with_capacity(num_tables);
        let mut total_sfnt_size: u32 = 12 + (num_tables as u32) * 16;
        for i in 0..num_tables {
            let off = 12 + i * 16;
            let tag = [sfnt[off], sfnt[off + 1], sfnt[off + 2], sfnt[off + 3]];
            let checksum =
                u32::from_be_bytes([sfnt[off + 4], sfnt[off + 5], sfnt[off + 6], sfnt[off + 7]]);
            let src_offset =
                u32::from_be_bytes([sfnt[off + 8], sfnt[off + 9], sfnt[off + 10], sfnt[off + 11]])
                    as usize;
            let orig_length = u32::from_be_bytes([
                sfnt[off + 12],
                sfnt[off + 13],
                sfnt[off + 14],
                sfnt[off + 15],
            ]) as usize;
            if src_offset.checked_add(orig_length)? > sfnt.len() {
                return None;
            }
            let padded_len = (orig_length + 3) & !3;
            total_sfnt_size = total_sfnt_size.checked_add(u32::try_from(padded_len).ok()?)?;
            table_entries.push((tag, checksum, src_offset, orig_length));
        }

        let mut woff_data_offset = 44 + num_tables * 20;
        let mut dir_bytes = Vec::with_capacity(num_tables * 20);
        let mut payload_bytes = Vec::new();

        for (tag, checksum, src_offset, orig_length) in table_entries {
            dir_bytes.extend_from_slice(&tag);
            dir_bytes.extend_from_slice(&u32::try_from(woff_data_offset).ok()?.to_be_bytes());
            dir_bytes.extend_from_slice(&u32::try_from(orig_length).ok()?.to_be_bytes());
            dir_bytes.extend_from_slice(&u32::try_from(orig_length).ok()?.to_be_bytes());
            dir_bytes.extend_from_slice(&checksum.to_be_bytes());

            payload_bytes.extend_from_slice(&sfnt[src_offset..src_offset + orig_length]);
            while payload_bytes.len() % 4 != 0 {
                payload_bytes.push(0);
            }
            woff_data_offset = 44 + num_tables * 20 + payload_bytes.len();
        }

        let total_woff_len = u32::try_from(44 + dir_bytes.len() + payload_bytes.len()).ok()?;
        let mut out = Vec::with_capacity(total_woff_len as usize);
        out.extend_from_slice(b"wOFF");
        out.extend_from_slice(flavor);
        out.extend_from_slice(&total_woff_len.to_be_bytes());
        out.extend_from_slice(&u16::try_from(num_tables).ok()?.to_be_bytes());
        out.extend_from_slice(&0_u16.to_be_bytes()); // reserved
        out.extend_from_slice(&total_sfnt_size.to_be_bytes());
        out.extend_from_slice(&1_u16.to_be_bytes()); // majorVersion
        out.extend_from_slice(&0_u16.to_be_bytes()); // minorVersion
        out.extend_from_slice(&0_u32.to_be_bytes()); // metaOffset
        out.extend_from_slice(&0_u32.to_be_bytes()); // metaLength
        out.extend_from_slice(&0_u32.to_be_bytes()); // metaOrigLength
        out.extend_from_slice(&0_u32.to_be_bytes()); // privOffset
        out.extend_from_slice(&0_u32.to_be_bytes()); // privLength
        out.extend_from_slice(&dir_bytes);
        out.extend_from_slice(&payload_bytes);
        Some(out)
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn loads_at_font_face_ttf_woff1_data_uri_and_local_file_with_isolation() {
        use base64::Engine as _;

        let engine = Engine::new();
        // Extract a real SFNT font binary from the host system's monospace font (distinct from default sans-serif).
        let probe = engine
            .layout_html_with(
                "<p style=\"font-family: monospace;\">ABC</p>",
                &RenderOptions::default(),
            )
            .unwrap();
        let mono_bytes: Vec<u8> = probe.pages[0]
            .fragments
            .iter()
            .find_map(|f| match &f.kind {
                FragmentKind::TextLine { runs, .. } => {
                    runs.first().map(|r| r.font.data.as_ref().as_ref().to_vec())
                }
                _ => None,
            })
            .expect("expected system monospace font bytes");

        // Skip TTC collections for single-face WOFF1 wrapping if needed, but always test data-URI + file loading.
        let ttf_b64 = base64::engine::general_purpose::STANDARD.encode(&mono_bytes);
        let woff1_opt = wrap_sfnt_as_woff1(&mono_bytes);

        // Write a temporary font file to test `base_dir` local file resolution.
        let tmp_dir = std::env::temp_dir().join("charta_font_face_test");
        let _ = fs::create_dir_all(&tmp_dir);
        let font_file = tmp_dir.join("local_brand.ttf");
        fs::write(&font_file, &mono_bytes).unwrap();

        let woff_rule = woff1_opt.as_ref().map_or_else(String::new, |woff| {
            let b64 = base64::engine::general_purpose::STANDARD.encode(woff);
            format!(
                r#"@font-face {{ font-family: "ChartaWoffAlias"; src: url("data:font/woff;base64,{b64}") format("woff"); }}"#
            )
        });

        let html = format!(
            r#"
            <style>
              @font-face {{
                font-family: "ChartaDataAlias";
                src: url("data:font/ttf;base64,{ttf_b64}") format("truetype");
              }}
              @font-face {{
                font-family: "ChartaFileAlias";
                src: url("local_brand.ttf") format("truetype");
              }}
              {woff_rule}
              .p1 {{ font-family: "ChartaDataAlias", sans-serif; }}
              .p2 {{ font-family: "ChartaFileAlias", sans-serif; }}
              .p3 {{ font-family: "ChartaWoffAlias", sans-serif; }}
            </style>
            <p class="p1">DATA</p>
            <p class="p2">FILE</p>
            <p class="p3">WOFF</p>
        "#
        );

        let opts = RenderOptions {
            base_dir: Some(tmp_dir.clone()),
            ..RenderOptions::default()
        };
        let layout = engine.layout_html_with(&html, &opts).unwrap();
        let mut matched_data = false;
        let mut matched_file = false;
        let mut matched_woff = false;
        for frag in &layout.pages[0].fragments {
            if let FragmentKind::TextLine { runs, .. } = &frag.kind {
                for run in runs {
                    let bytes = run.font.data.as_ref().as_ref();
                    if run.text.contains("DATA") && bytes == mono_bytes.as_slice() {
                        matched_data = true;
                    }
                    if run.text.contains("FILE") && bytes == mono_bytes.as_slice() {
                        matched_file = true;
                    }
                    if run.text.contains("WOFF") && bytes.len() >= 12 {
                        // WOFF1 decompression reconstructs SFNT tables (byte size & header match SFNT).
                        matched_woff = bytes[0..4] == mono_bytes[0..4];
                    }
                }
            }
        }
        assert!(
            matched_data,
            "expected @font-face data URI alias to shape with registered font"
        );
        assert!(
            matched_file,
            "expected @font-face local file alias to shape with registered font"
        );
        if woff1_opt.is_some() {
            assert!(
                matched_woff,
                "expected @font-face WOFF1 alias to decompress and shape"
            );
        }

        // Render to deterministic PDF.
        let pdf1 = engine.render_html_with(&html, &opts).unwrap();
        let pdf2 = engine.render_html_with(&html, &opts).unwrap();
        assert_valid_pdf(&pdf1, "@font-face pdf");
        assert_eq!(pdf1, pdf2, "@font-face PDF output must be deterministic");

        // Isolation check: a subsequent render WITHOUT `@font-face` on the same Engine must NOT see "ChartaDataAlias".
        let default_sans = engine
            .layout_html_with(
                "<p style=\"font-family: sans-serif;\">ISOLATED</p>",
                &RenderOptions::default(),
            )
            .unwrap();
        let sans_bytes: Vec<u8> = default_sans.pages[0]
            .fragments
            .iter()
            .find_map(|f| match &f.kind {
                FragmentKind::TextLine { runs, .. } => {
                    runs.first().map(|r| r.font.data.as_ref().as_ref().to_vec())
                }
                _ => None,
            })
            .unwrap();

        let isolated = engine
            .layout_html_with(
                "<p style=\"font-family: 'ChartaDataAlias', sans-serif;\">ISOLATED</p>",
                &RenderOptions::default(),
            )
            .unwrap();
        let isolated_bytes: Vec<u8> = isolated.pages[0]
            .fragments
            .iter()
            .find_map(|f| match &f.kind {
                FragmentKind::TextLine { runs, .. } => {
                    runs.first().map(|r| r.font.data.as_ref().as_ref().to_vec())
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(
            isolated_bytes, sans_bytes,
            "@font-face alias from previous document must not leak into subsequent renders"
        );

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn renders_hermetically_without_system_fonts_including_generic_fallback_and_svg() {
        let host = Engine::new();
        let probe = host
            .layout_html_with("<p>Probe</p>", &RenderOptions::default())
            .unwrap();
        let font_bytes: Vec<u8> = probe.pages[0]
            .fragments
            .iter()
            .find_map(|f| match &f.kind {
                FragmentKind::TextLine { runs, .. } => {
                    runs.first().map(|r| r.font.data.as_ref().as_ref().to_vec())
                }
                _ => None,
            })
            .expect("expected host system font bytes");

        // Hermetic engine (zero OS system fonts — identical to wasm32).
        let hermetic = Engine::new_without_system_fonts();
        hermetic.register_font(font_bytes.clone());

        let html = r##"
            <style>
              @page { size: A4; margin: 20mm; @bottom-center { content: "Page " counter(page); } }
              body { font-family: sans-serif; font-size: 11pt; }
            </style>
            <h1>Hermetic PDF</h1>
            <p>Rendered with zero OS system fonts via automatic generic-family fallback.</p>
            <svg width="160" height="40" viewBox="0 0 160 40" xmlns="http://www.w3.org/2000/svg">
              <rect x="0" y="0" width="160" height="40" fill="#0f172a" rx="4" />
              <text x="80" y="25" font-size="12" text-anchor="middle" fill="#ffffff">WASM SVG</text>
            </svg>
        "##;

        let layout = hermetic
            .layout_html_with(html, &RenderOptions::default())
            .unwrap();
        assert_eq!(layout.pages.len(), 1);
        let saw_text_run = layout.pages[0].fragments.iter().any(|f| {
            matches!(
                &f.kind,
                FragmentKind::TextLine { runs, .. }
                if runs.iter().any(|r| r.text.contains("Hermetic PDF") && r.font.data.as_ref().as_ref() == font_bytes.as_slice())
            )
        });
        assert!(
            saw_text_run,
            "expected generic sans-serif text to shape with registered custom font"
        );

        let pdf1 = hermetic.render_html(html).unwrap();
        let pdf2 = hermetic.render_html(html).unwrap();
        assert_valid_pdf(&pdf1, "hermetic pdf");
        assert_eq!(
            pdf1, pdf2,
            "hermetic PDF must be byte-for-byte deterministic"
        );
        let lossy = String::from_utf8_lossy(&pdf1);
        assert!(lossy.contains("/FontDescriptor"));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn renders_milestone_11_everyday_css_and_typography_end_to_end() {
        let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
        let html = format!(
            r#"<!DOCTYPE html>
            <html lang="en">
              <head>
                <meta charset="utf-8" />
                <title>Milestone 11 Everyday CSS Showcase</title>
                <style>
                  @page {{ size: A4; margin: 18mm; }}
                  body {{ font-size: 11pt; line-height: 1.45; counter-reset: sec; }}
                  h2 {{ counter-increment: sec; }}
                  h2::before {{ content: "Section " counter(sec) ": "; color: #1d4ed8; }}
                  .tag::after {{ content: " [" attr(data-badge) "]"; color: #059669; font-weight: 700; }}
                  .bar::before {{ content: ""; display: block; height: 4pt; background: linear-gradient(90deg, #2563eb, #9333ea); margin-bottom: 6pt; }}
                  .deco-solid {{ text-decoration: underline #1d4ed8; }}
                  .deco-double {{ text-decoration: underline double #0f172a; }}
                  .deco-dashed {{ text-decoration: line-through dashed #dc2626 1.5pt; }}
                  .deco-dotted {{ text-decoration: overline dotted #059669; }}
                  .deco-wavy {{ text-decoration: underline wavy #d97706; }}
                  .pre-box {{ white-space: pre; font-family: monospace; background: #f8fafc; padding: 6pt; }}
                  .nowrap-line {{ white-space: nowrap; }}
                  .wrap-narrow {{ width: 90pt; overflow-wrap: break-word; border: 1pt solid #cbd5e1; padding: 4pt; }}
                  .break-narrow {{ width: 90pt; word-break: break-all; border: 1pt solid #cbd5e1; padding: 4pt; }}
                  .indent-p {{ text-indent: 24pt; }}
                  .clip-card {{
                    width: 180pt;
                    height: 36pt;
                    overflow: hidden;
                    border: 1pt solid #94a3b8;
                    border-radius: 6pt;
                    padding: 6pt;
                  }}
                  .grad-card {{
                    padding: 12pt;
                    border-radius: 8pt;
                    color: #ffffff;
                    background-image: linear-gradient(135deg, #1d4ed8, #7c3aed 60%, #db2777);
                    box-shadow: 0 4pt 12pt rgba(15, 23, 42, 0.35), inset 0 1pt 3pt rgba(255, 255, 255, 0.4);
                    margin: 10pt 0;
                  }}
                  .radial-card {{
                    padding: 10pt;
                    border-radius: 6pt;
                    background-image: radial-gradient(circle at top left, #fef08a, #f97316);
                    box-shadow: 4pt 4pt 0 #0f172a;
                    margin: 10pt 0;
                  }}
                  .conic-card {{
                    width: 60pt;
                    height: 60pt;
                    border-radius: 30pt;
                    background-image: conic-gradient(from 45deg, #ef4444, #eab308, #22c55e, #3b82f6, #ef4444);
                    margin: 8pt 0;
                  }}
                  .bg-url {{
                    width: 120pt;
                    height: 30pt;
                    background-image: url("data:image/png;base64,{png_b64}");
                    background-size: 10pt 10pt;
                    background-repeat: repeat;
                    border: 1pt solid #64748b;
                  }}
                  .fade-box {{ opacity: 0.55; background: #e2e8f0; padding: 8pt; margin: 8pt 0; }}
                  .ghost-box {{ visibility: hidden; height: 18pt; }}
                  .ghost-box .revealed {{ visibility: visible; }}
                  .rot-box {{
                    width: 140pt;
                    padding: 8pt;
                    background: #dbeafe;
                    border: 1pt solid #1d4ed8;
                    transform: translate(12pt, 4pt) rotate(3deg) scale(1.02);
                    transform-origin: left center;
                    margin: 10pt 0;
                  }}
                  ol.roman {{ list-style-type: upper-roman; list-style-position: outside; }}
                  ul.sq {{ list-style: square inside; }}
                  ul.img-list {{ list-style-image: url("data:image/png;base64,{png_b64}"); }}
                </style>
              </head>
              <body>
                <div class="bar">
                  <h1>Everyday CSS &amp; Typography</h1>
                </div>
                <h2>Decorations &amp; Wrapping</h2>
                <p class="tag" data-badge="v0.2">
                  <span class="deco-solid">Solid</span>,
                  <span class="deco-double">Double</span>,
                  <span class="deco-dashed">Dashed</span>,
                  <span class="deco-dotted">Dotted</span>,
                  <span class="deco-wavy">Wavy</span>.
                </p>
                <div class="pre-box">fn main() {{
    println!("hello   charta");
}}</div>
                <p class="nowrap-line">Single-line non-wrapping status banner.</p>
                <div class="wrap-narrow">ExtraordinarilyLongUnbrokenWordInsideBox</div>
                <div class="break-narrow">BreakAllArbitraryTokenIdentifierHere</div>
                <p class="indent-p">First line is indented by 24pt while subsequent lines return cleanly to the left margin of the paragraph.</p>

                <h2>Visual Effects &amp; Lists</h2>
                <div class="clip-card">Line 1<br>Line 2<br>Line 3<br>Clipped Line 4</div>
                <div class="grad-card">Linear gradient with blurred drop shadow and inset highlight.</div>
                <div class="radial-card">Radial gradient with crisp offset shadow.</div>
                <div class="conic-card"></div>
                <div class="bg-url"></div>
                <div class="fade-box">Semi-transparent group (<span style="opacity: 0.5">nested inline opacity</span>).</div>
                <div class="ghost-box">Invisible spacer <span class="revealed">Revealed child</span></div>
                <div class="rot-box">2D transformed card</div>
                <ol class="roman" start="2">
                  <li>Second</li>
                  <li>Third</li>
                </ol>
                <ul class="sq">
                  <li>Inside square bullet</li>
                </ul>
                <ul class="img-list">
                  <li>Custom image marker</li>
                </ul>
              </body>
            </html>"#
        );

        let engine = Engine::new();
        let pdf1 = engine.render_html(&html).unwrap();
        let pdf2 = engine.render_html(&html).unwrap();
        assert_valid_pdf(&pdf1, "milestone 11 showcase");
        assert_eq!(
            pdf1, pdf2,
            "Milestone 11 PDF must be byte-for-byte deterministic"
        );
        let lossy = String::from_utf8_lossy(&pdf1);
        assert!(lossy.contains("/Shading"), "expected PDF gradient shading");
        assert!(
            lossy.contains("/ExtGState"),
            "expected PDF transparency / opacity ExtGState"
        );

        // Also verify strict PDF/UA-1 compliance with all Milestone 11 features active!
        let ua_opts = RenderOptions {
            pdf_standard: PdfStandard::PdfUa1,
            ..RenderOptions::default()
        };
        let ua_pdf = engine.render_html_with(&html, &ua_opts).unwrap();
        assert_valid_pdf(&ua_pdf, "milestone 11 PDF/UA-1");
        assert!(String::from_utf8_lossy(&ua_pdf).contains("pdfuaid:part>1</pdfuaid:part"));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn renders_milestone_12_book_positioning_floats_toc_and_footnotes_end_to_end() {
        let html = r##"<!DOCTYPE html>
            <html lang="en">
              <head>
                <title>Milestone 12 Book Showcase</title>
                <style>
                  @page {
                    size: A5;
                    margin: 18mm 16mm;
                    @bottom-center {
                      content: "Page " counter(page) " of " counter(pages);
                      font-size: 8pt;
                      color: #64748b;
                    }
                    @footnote {
                      border-top: 0.75pt solid #475569;
                      padding-top: 5pt;
                      margin-top: 10pt;
                    }
                  }
                  body { margin: 0; font-size: 10pt; line-height: 1.45; color: #0f172a; }
                  .watermark {
                    position: fixed;
                    top: 42%;
                    left: 18%;
                    font-size: 36pt;
                    font-weight: 700;
                    color: #e2e8f0;
                    opacity: 0.45;
                    transform: rotate(-30deg);
                    z-index: -1;
                  }
                  .hero {
                    position: relative;
                    padding: 12pt;
                    background: #f1f5f9;
                    border: 1pt solid #cbd5e1;
                    margin-bottom: 12pt;
                  }
                  .stamp {
                    position: absolute;
                    top: 6pt;
                    right: 8pt;
                    padding: 2pt 6pt;
                    background: #1d4ed8;
                    color: #ffffff;
                    font-size: 8pt;
                    font-weight: 700;
                    z-index: 5;
                  }
                  .toc { list-style: none; padding: 0; margin: 8pt 0; }
                  .toc li { margin: 4pt 0; }
                  .toc a { color: #0f172a; }
                  .toc a::after {
                    content: " " leader('.') " " target-counter(attr(href), page);
                  }
                  .pullquote {
                    float: left;
                    width: 110pt;
                    padding: 8pt;
                    margin: 0 10pt 6pt 0;
                    background: #eff6ff;
                    border-left: 3pt solid #2563eb;
                    font-style: italic;
                  }
                  .after-quote { clear: both; margin-top: 8pt; }
                  .chapter { break-before: always; }
                  .fn { float: footnote; }
                </style>
              </head>
              <body>
                <div class="watermark">DRAFT</div>
                <div class="hero">
                  <div class="stamp">v0.2</div>
                  <h1>Charta Book Paged Media</h1>
                  <p>Positioning, floats, ToC leaders, and CSS footnotes.</p>
                </div>
                <h2>Table of Contents</h2>
                <ul class="toc">
                  <li><a href="#ch1">Chapter 1: Floats &amp; Wrapping</a></li>
                  <li><a href="#ch2">Chapter 2: Footnotes &amp; Citations</a></li>
                </ul>

                <h2 id="ch1" class="chapter">Chapter 1: Floats &amp; Wrapping</h2>
                <div class="pullquote">Pure-Rust fragmentation-first layout without headless Chromium.</div>
                <p>This paragraph wraps smoothly around the floated pull-quote box on the left and automatically expands back to the full printable width once the line boxes pass below the float's bottom edge. Additional text ensures wrapping spans several lines cleanly.</p>
                <p class="after-quote">This paragraph uses clear: both to start cleanly below all active floats.</p>

                <h2 id="ch2" class="chapter">Chapter 2: Footnotes &amp; Citations</h2>
                <p>Academic and legal publications rely on CSS footnotes<span class="fn">W3C CSS Generated Content for Paged Media Module (GCPM) Level 3.</span> anchored neatly to the bottom of the page where they are cited<span class="fn">Footnotes stay on the same page as their call marker.</span> without overlapping body lines.</p>
              </body>
            </html>"##;

        let engine = Engine::new();
        let pdf1 = engine.render_html(html).unwrap();
        let pdf2 = engine.render_html(html).unwrap();
        assert_valid_pdf(&pdf1, "milestone 12 book showcase");
        assert_eq!(
            pdf1, pdf2,
            "Milestone 12 PDF must be byte-for-byte deterministic"
        );
        let lossy = String::from_utf8_lossy(&pdf1);
        assert!(
            lossy.contains("/Subtype /Link") || lossy.contains("/Subtype/Link"),
            "expected clickable ToC link annotations in PDF"
        );

        // Verify strict PDF/UA-1 compliance with all Milestone 12 features active!
        let ua_opts = RenderOptions {
            pdf_standard: PdfStandard::PdfUa1,
            ..RenderOptions::default()
        };
        let ua_pdf = engine.render_html_with(html, &ua_opts).unwrap();
        assert_valid_pdf(&ua_pdf, "milestone 12 PDF/UA-1");
        assert!(String::from_utf8_lossy(&ua_pdf).contains("pdfuaid:part>1</pdfuaid:part"));
    }
}
