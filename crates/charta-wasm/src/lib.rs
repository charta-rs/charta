//! Pure-Rust WebAssembly bindings for Charta (`wasm32-unknown-unknown`).
//!
//! Supports two complementary target surfaces:
//! - **`js` (default):** Ergonomic JavaScript/TypeScript bindings via `wasm-bindgen` for
//!   browsers, Cloudflare Workers, Deno, Bun, and Node.js.
//! - **`raw-abi`:** Zero-import linear-memory C-style ABI for universal WebAssembly runtimes
//!   (`wasmtime`, `wazero`, `wasmer`, Python, Go, Rust plugins).
//!
//! Because WebAssembly sandboxes do not expose host OS fonts, register one or more font files
//! (`.ttf`, `.otf`, `.ttc`, `.woff`, or `.woff2`) via `registerFont` / `registerFontWithFamily`
//! or embed `@font-face` `data:` URIs directly in CSS.

use std::sync::Arc;

use charta_css::Pt;
use charta_pdf::{
    Edges, Engine, MemoryResourceLoader, PageSize, PdfAttachment, PdfDateTime, PdfStandard,
    RenderOptions, RenderProfile, ResourceLimits,
};

/// Core system-font-free engine state shared by both `js` and `raw-abi` entry points.
pub struct CoreWasmEngine {
    engine: Engine,
    options: RenderOptions,
    resources: MemoryResourceLoader,
}

impl Default for CoreWasmEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl CoreWasmEngine {
    /// Creates a new WASM-ready Charta engine with OS system font discovery disabled.
    #[must_use]
    pub fn new() -> Self {
        Self {
            engine: Engine::new_without_system_fonts(),
            options: RenderOptions::default(),
            resources: MemoryResourceLoader::new(),
        }
    }

    /// Registers an in-memory `.ttf`, `.otf`, `.ttc`, `.woff`, or `.woff2` font file.
    pub fn register_font(&self, data: Vec<u8>) {
        self.engine.register_font(data);
    }

    /// Registers an in-memory font file under an explicit CSS `font-family` alias name.
    pub fn register_font_with_family(&self, data: Vec<u8>, family_name: Option<&str>) {
        self.engine.register_font_with_family(data, family_name);
    }

    /// Registers a virtual in-memory resource (`url -> bytes`) for `<img src>`,
    /// `<link rel="stylesheet">`, `@import`, `@font-face`, CSS `background-image`,
    /// or `<link rel="attachment">`.
    pub fn register_resource(&mut self, url: impl Into<String>, data: Vec<u8>) {
        self.resources.insert(url, data);
    }

    /// Removes all registered virtual in-memory resources.
    pub fn clear_resources(&mut self) {
        self.resources.clear();
    }

    fn effective_options(&self, extra_stylesheets: Vec<String>) -> RenderOptions {
        let mut opts = self.options.clone();
        opts.extra_stylesheets = extra_stylesheets;
        if !self.resources.is_empty() {
            opts.resource_loader = Some(Arc::new(self.resources.clone()));
        }
        opts
    }

    /// Sets the default physical page dimensions in PDF points (1 in = 72 pt).
    pub fn set_default_page_size(&mut self, width_pt: f32, height_pt: f32) {
        if width_pt.is_finite() && height_pt.is_finite() && width_pt > 0.0 && height_pt > 0.0 {
            self.options.default_page.size = PageSize {
                width: Pt(width_pt),
                height: Pt(height_pt),
            };
        }
    }

    /// Sets the default page margins in PDF points (top, right, bottom, left).
    pub fn set_default_margins(&mut self, top: f32, right: f32, bottom: f32, left: f32) {
        if [top, right, bottom, left]
            .iter()
            .all(|v| v.is_finite() && *v >= 0.0)
        {
            self.options.default_page.margin = Edges {
                top: Pt(top),
                right: Pt(right),
                bottom: Pt(bottom),
                left: Pt(left),
            };
        }
    }

    /// Configures hard resource budgets protecting browsers and edge isolates from untrusted HTML.
    pub fn set_limits(&mut self, max_dom_nodes: usize, max_pages: usize, max_nesting_depth: usize) {
        self.options.limits = ResourceLimits {
            max_dom_nodes,
            max_pages,
            max_nesting_depth,
        };
    }

    /// Configures target PDF conformance / accessibility / archival standard.
    pub fn set_pdf_standard(&mut self, standard: PdfStandard) {
        self.options.pdf_standard = standard;
    }

    /// Sets an explicit deterministic document creation date for PDF/A and XMP metadata.
    pub fn set_creation_date(&mut self, date: Option<PdfDateTime>) {
        self.options.creation_date = date;
    }

    /// Appends an embedded file attachment (for PDF 1.7 / PDF/A-3b / Factur-X).
    pub fn add_attachment(&mut self, attachment: PdfAttachment) {
        self.options.attachments.push(attachment);
    }

    /// Removes all queued embedded file attachments.
    pub fn clear_attachments(&mut self) {
        self.options.attachments.clear();
    }

    /// Configures optional PDF/XMP document metadata overrides.
    pub fn set_metadata(
        &mut self,
        title: Option<String>,
        language: Option<String>,
        description: Option<String>,
        author: Option<String>,
    ) {
        self.options.metadata.title = title;
        self.options.metadata.language = language;
        self.options.metadata.description = description;
        self.options.metadata.authors.clear();
        if let Some(a) = author.filter(|s| !s.is_empty()) {
            self.options.metadata.authors.push(a);
        }
    }

    /// Renders HTML (plus optional extra CSS stylesheets) into deterministic PDF bytes and stats.
    ///
    /// # Errors
    /// Returns a human-readable error message if parsing, layout, or PDF serialization fails.
    pub fn render_profiled(
        &self,
        html: &str,
        extra_stylesheets: Vec<String>,
    ) -> Result<(Vec<u8>, RenderProfile), String> {
        let opts = self.effective_options(extra_stylesheets);
        self.engine
            .render_html_profiled(html, &opts)
            .map_err(|err| err.to_string())
    }

    /// Parses, styles, lays out, and paints HTML into an inspectable, sliceable [`charta_pdf::Document`].
    ///
    /// # Errors
    /// Returns a human-readable error message if parsing or layout fails.
    pub fn layout_document(
        &self,
        html: &str,
        extra_stylesheets: Vec<String>,
    ) -> Result<charta_pdf::Document, String> {
        let opts = self.effective_options(extra_stylesheets);
        self.engine
            .render_document_with(html, &opts)
            .map_err(|err| err.to_string())
    }

    /// Renders a sliced and/or reordered subset of pages from an HTML document directly to PDF bytes.
    ///
    /// # Errors
    /// Returns a human-readable error message if layout, page indexing, or PDF serialization fails.
    pub fn render_html_pages(
        &self,
        html: &str,
        extra_stylesheets: Vec<String>,
        page_indices: &[usize],
    ) -> Result<Vec<u8>, String> {
        self.layout_document(html, extra_stylesheets)?
            .to_pdf_pages(page_indices)
            .map_err(|err| err.to_string())
    }

    /// Renders and merges multiple HTML documents into a single deterministic PDF.
    ///
    /// # Errors
    /// Returns a human-readable error message if any document fails layout, merging, or PDF emission.
    pub fn merge_htmls(
        &self,
        htmls: &[String],
        extra_stylesheets: Vec<String>,
    ) -> Result<Vec<u8>, String> {
        let opts = self.effective_options(extra_stylesheets);
        self.engine
            .merge_htmls(htmls, &opts)
            .map_err(|err| err.to_string())
    }
}

#[cfg(feature = "js")]
mod js_api {
    use wasm_bindgen::prelude::*;

    use super::CoreWasmEngine;

    /// Result object returned by [`ChartaEngine::render_html_profiled`].
    #[wasm_bindgen]
    pub struct WasmRenderResult {
        pdf: Vec<u8>,
        pages: usize,
        dom_nodes: usize,
        pdf_bytes: usize,
    }

    #[wasm_bindgen]
    impl WasmRenderResult {
        /// Deterministic PDF file bytes (`Uint8Array` in JavaScript).
        #[wasm_bindgen(getter)]
        #[must_use]
        pub fn pdf(&self) -> Vec<u8> {
            self.pdf.clone()
        }

        /// Total number of paginated PDF pages produced.
        #[wasm_bindgen(getter)]
        #[must_use]
        pub fn pages(&self) -> usize {
            self.pages
        }

        /// Total number of DOM nodes parsed from the HTML input.
        #[wasm_bindgen(getter, js_name = domNodes)]
        #[must_use]
        pub fn dom_nodes(&self) -> usize {
            self.dom_nodes
        }

        /// Length of the serialized PDF buffer in bytes.
        #[wasm_bindgen(getter, js_name = pdfBytes)]
        #[must_use]
        pub fn pdf_bytes(&self) -> usize {
            self.pdf_bytes
        }
    }

    /// Laid-out multi-page document handle supporting page inspection, slicing, and merging.
    #[wasm_bindgen]
    pub struct WasmDocument {
        inner: charta_pdf::Document,
    }

    #[wasm_bindgen]
    impl WasmDocument {
        /// Total number of paginated pages in this document.
        #[wasm_bindgen(getter, js_name = pageCount)]
        #[must_use]
        pub fn page_count(&self) -> usize {
            self.inner.page_count()
        }

        /// Total number of outline bookmarks in this document.
        #[wasm_bindgen(getter, js_name = bookmarkCount)]
        #[must_use]
        pub fn bookmark_count(&self) -> usize {
            self.inner.bookmarks().len()
        }

        /// Effective document title, if set.
        #[wasm_bindgen(getter)]
        #[must_use]
        pub fn title(&self) -> Option<String> {
            self.inner.title().map(ToOwned::to_owned)
        }

        /// Target PDF conformance standard string (e.g., `"standard"`, `"pdf/a-3a"`, `"pdf/a-4"`).
        #[wasm_bindgen(getter, js_name = pdfStandard)]
        #[must_use]
        pub fn pdf_standard(&self) -> String {
            self.inner.pdf_standard().as_str().to_owned()
        }

        /// Physical width in PDF points of the zero-based page at `index`.
        #[wasm_bindgen(js_name = pageWidth)]
        #[must_use]
        pub fn page_width(&self, index: usize) -> Option<f32> {
            self.inner.pages().get(index).map(|p| p.width)
        }

        /// Physical height in PDF points of the zero-based page at `index`.
        #[wasm_bindgen(js_name = pageHeight)]
        #[must_use]
        pub fn page_height(&self, index: usize) -> Option<f32> {
            self.inner.pages().get(index).map(|p| p.height)
        }

        /// Serializes the entire document into deterministic PDF bytes (`Uint8Array`).
        ///
        /// # Errors
        /// Throws a JS `Error` string if validation or serialization fails.
        #[wasm_bindgen(js_name = toPdf)]
        pub fn to_pdf(&self) -> Result<Vec<u8>, JsValue> {
            self.inner
                .to_pdf()
                .map_err(|err| JsValue::from_str(&err.to_string()))
        }

        /// Serializes a sliced and/or reordered subset of zero-based page indices to PDF bytes.
        ///
        /// # Errors
        /// Throws a JS `Error` string if `page_indices` is empty, out of range, or PDF emission fails.
        #[wasm_bindgen(js_name = renderPages)]
        pub fn render_pages(&self, page_indices: &[usize]) -> Result<Vec<u8>, JsValue> {
            self.inner
                .to_pdf_pages(page_indices)
                .map_err(|err| JsValue::from_str(&err.to_string()))
        }

        /// Returns a new [`WasmDocument`] containing the sliced and/or reordered pages.
        ///
        /// # Errors
        /// Throws a JS `Error` string if `page_indices` is empty or out of range.
        #[wasm_bindgen(js_name = slicePages)]
        pub fn slice_pages(&self, page_indices: &[usize]) -> Result<Self, JsValue> {
            let sliced = self
                .inner
                .slice_pages(page_indices)
                .map_err(|err| JsValue::from_str(&err.to_string()))?;
            Ok(Self { inner: sliced })
        }

        /// Returns a new [`WasmDocument`] merging `self` followed by `other`.
        ///
        /// # Errors
        /// Throws a JS `Error` string if merging fails.
        #[wasm_bindgen(js_name = mergeWith)]
        pub fn merge_with(&self, other: &Self) -> Result<Self, JsValue> {
            let merged = charta_pdf::Document::merge(&[&self.inner, &other.inner])
                .map_err(|err| JsValue::from_str(&err.to_string()))?;
            Ok(Self { inner: merged })
        }

        /// Stamps `overlay` onto every page of `self` (cycling overlay pages modulo `overlay.pageCount`),
        /// behind base content when `background` is `true` or in front when `false`.
        ///
        /// # Errors
        /// Throws a JS `Error` string if either document is empty.
        #[wasm_bindgen]
        pub fn overlay(&self, overlay: &Self, background: bool) -> Result<Self, JsValue> {
            let mode = if background {
                charta_pdf::OverlayMode::Background
            } else {
                charta_pdf::OverlayMode::Foreground
            };
            let stamped = self
                .inner
                .overlay(&overlay.inner, mode)
                .map_err(|err| JsValue::from_str(&err.to_string()))?;
            Ok(Self { inner: stamped })
        }
    }

    /// Reusable pure-Rust HTML+CSS Paged Media to PDF engine for browsers and edge workers.
    ///
    /// Instantiate once, register your `.ttf`/`.otf`/`.woff`/`.woff2` fonts via
    /// `registerFont` / `registerFontWithFamily` (or embed `@font-face` data URIs in CSS),
    /// and call `renderHtml` across as many documents as needed.
    #[wasm_bindgen]
    pub struct ChartaEngine {
        inner: CoreWasmEngine,
    }

    impl Default for ChartaEngine {
        fn default() -> Self {
            Self::new()
        }
    }

    #[wasm_bindgen]
    impl ChartaEngine {
        /// Creates a new reusable `ChartaEngine` instance.
        #[wasm_bindgen(constructor)]
        #[must_use]
        pub fn new() -> Self {
            Self {
                inner: CoreWasmEngine::new(),
            }
        }

        /// Registers an in-memory `.ttf`, `.otf`, `.ttc`, `.woff`, or `.woff2` font binary.
        #[wasm_bindgen(js_name = registerFont)]
        pub fn register_font(&self, data: &[u8]) {
            self.inner.register_font(data.to_vec());
        }

        /// Registers an in-memory font binary under an optional explicit CSS `font-family` alias.
        #[wasm_bindgen(js_name = registerFontWithFamily)]
        #[allow(clippy::needless_pass_by_value)]
        pub fn register_font_with_family(&self, data: &[u8], family_name: Option<String>) {
            self.inner
                .register_font_with_family(data.to_vec(), family_name.as_deref());
        }

        /// Registers an in-memory virtual asset (`url -> bytes`) for `<img src>`,
        /// `<link rel="stylesheet">`, `@import`, `@font-face`, CSS `background-image`,
        /// or `<link rel="attachment">`.
        #[wasm_bindgen(js_name = registerResource)]
        pub fn register_resource(&mut self, url: &str, data: &[u8]) {
            self.inner.register_resource(url, data.to_vec());
        }

        /// Removes all registered virtual in-memory resources.
        #[wasm_bindgen(js_name = clearResources)]
        pub fn clear_resources(&mut self) {
            self.inner.clear_resources();
        }

        /// Sets the default page size in PDF points (1 inch = 72 pt; A4 = 595.28 x 841.89 pt).
        #[wasm_bindgen(js_name = setDefaultPageSize)]
        pub fn set_default_page_size(&mut self, width_pt: f32, height_pt: f32) {
            self.inner.set_default_page_size(width_pt, height_pt);
        }

        /// Sets the default page margins in PDF points (`top`, `right`, `bottom`, `left`).
        #[wasm_bindgen(js_name = setDefaultMargins)]
        pub fn set_default_margins(&mut self, top: f32, right: f32, bottom: f32, left: f32) {
            self.inner.set_default_margins(top, right, bottom, left);
        }

        /// Configures resource limits (`maxDomNodes`, `maxPages`, `maxNestingDepth`).
        #[wasm_bindgen(js_name = setLimits)]
        pub fn set_limits(
            &mut self,
            max_dom_nodes: usize,
            max_pages: usize,
            max_nesting_depth: usize,
        ) {
            self.inner
                .set_limits(max_dom_nodes, max_pages, max_nesting_depth);
        }

        /// Sets the target PDF conformance standard
        /// (`"standard"`, `"tagged"`, `"pdf/ua-1"`, `"pdf/a-2b"`, `"pdf/a-2a"`, `"pdf/a-3b"`,
        /// `"pdf/a-3a"`, `"pdf/a-4"`, `"pdf/a-4f"`, or `"pdf/a-4e"`).
        ///
        /// # Errors
        /// Throws a JS `Error` string if `standard` is not a recognized profile name.
        #[wasm_bindgen(js_name = setPdfStandard)]
        pub fn set_pdf_standard(&mut self, standard: &str) -> Result<(), JsValue> {
            let parsed = super::PdfStandard::parse(standard).ok_or_else(|| {
                JsValue::from_str(&format!(
                    "unsupported pdf standard {standard:?}; expected 'standard', 'tagged', 'pdf/ua-1', 'pdf/a-2b', 'pdf/a-2a', 'pdf/a-3b', 'pdf/a-3a', 'pdf/a-4', 'pdf/a-4f', or 'pdf/a-4e'"
                ))
            })?;
            self.inner.set_pdf_standard(parsed);
            Ok(())
        }

        /// Sets an explicit ISO 8601 creation date (e.g. `"2026-12-22T09:00:00Z"`), or clears it when `null`/`undefined`.
        ///
        /// # Errors
        /// Throws a JS `Error` string if the timestamp string cannot be parsed.
        #[wasm_bindgen(js_name = setCreationDate)]
        #[allow(clippy::needless_pass_by_value)]
        pub fn set_creation_date(&mut self, iso8601: Option<String>) -> Result<(), JsValue> {
            let parsed = match iso8601.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                None => None,
                Some(raw) => Some(super::PdfDateTime::parse_iso8601(raw).ok_or_else(|| {
                    JsValue::from_str(&format!("invalid ISO 8601 creation date {raw:?}"))
                })?),
            };
            self.inner.set_creation_date(parsed);
            Ok(())
        }

        /// Queues an embedded file attachment for PDF 1.7 / PDF/A-3 / PDF/A-4f / PDF/A-4e output.
        ///
        /// # Errors
        /// Throws a JS `Error` string if `relationship` is not a recognized `/AFRelationship` value.
        #[wasm_bindgen(js_name = addAttachment)]
        #[allow(clippy::needless_pass_by_value)]
        pub fn add_attachment(
            &mut self,
            filename: &str,
            data: &[u8],
            mime_type: Option<String>,
            description: Option<String>,
            relationship: Option<String>,
        ) -> Result<(), JsValue> {
            let rel = match relationship
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                None => charta_pdf::AttachmentRelationship::Unspecified,
                Some(r) => charta_pdf::AttachmentRelationship::parse(r).ok_or_else(|| {
                    JsValue::from_str(&format!(
                        "unsupported attachment relationship {r:?}; expected 'source', 'data', 'alternative', 'supplement', or 'unspecified'"
                    ))
                })?,
            };
            let mut att = super::PdfAttachment::new(filename, data.to_vec()).with_relationship(rel);
            if let Some(m) = mime_type {
                att = att.with_mime_type(m);
            }
            if let Some(d) = description {
                att = att.with_description(d);
            }
            self.inner.add_attachment(att);
            Ok(())
        }

        /// Queues a Factur-X / `ZUGFeRD` 2.x invoice XML attachment (`factur-x.xml`, `text/xml`, `Alternative`).
        #[wasm_bindgen(js_name = addFacturX)]
        pub fn add_factur_x(&mut self, xml: &[u8]) {
            self.inner
                .add_attachment(super::PdfAttachment::factur_x(xml.to_vec()));
        }

        /// Clears all queued embedded file attachments.
        #[wasm_bindgen(js_name = clearAttachments)]
        pub fn clear_attachments(&mut self) {
            self.inner.clear_attachments();
        }

        /// Sets optional PDF/XMP document metadata overrides (`title`, `language`, `description`, `author`).
        #[wasm_bindgen(js_name = setMetadata)]
        pub fn set_metadata(
            &mut self,
            title: Option<String>,
            language: Option<String>,
            description: Option<String>,
            author: Option<String>,
        ) {
            self.inner
                .set_metadata(title, language, description, author);
        }

        /// Renders an HTML+CSS string into deterministic PDF bytes (`Uint8Array`).
        ///
        /// # Errors
        /// Throws a JS `Error` string if rendering fails or exceeds resource limits.
        #[wasm_bindgen(js_name = renderHtml)]
        pub fn render_html(&self, html: &str) -> Result<Vec<u8>, JsValue> {
            let (pdf, _) = self
                .inner
                .render_profiled(html, Vec::new())
                .map_err(|msg| JsValue::from_str(&msg))?;
            Ok(pdf)
        }

        /// Renders an HTML string with additional author CSS stylesheets into PDF bytes.
        ///
        /// # Errors
        /// Throws a JS `Error` string if rendering fails or exceeds resource limits.
        #[wasm_bindgen(js_name = renderHtmlWithCss)]
        pub fn render_html_with_css(
            &self,
            html: &str,
            extra_css: Vec<String>,
        ) -> Result<Vec<u8>, JsValue> {
            let (pdf, _) = self
                .inner
                .render_profiled(html, extra_css)
                .map_err(|msg| JsValue::from_str(&msg))?;
            Ok(pdf)
        }

        /// Lays out HTML (plus optional extra CSS) into an inspectable, sliceable [`WasmDocument`].
        ///
        /// # Errors
        /// Throws a JS `Error` string if parsing or layout fails.
        #[wasm_bindgen(js_name = layoutHtml)]
        pub fn layout_html(
            &self,
            html: &str,
            extra_css: Vec<String>,
        ) -> Result<WasmDocument, JsValue> {
            let inner = self
                .inner
                .layout_document(html, extra_css)
                .map_err(|msg| JsValue::from_str(&msg))?;
            Ok(WasmDocument { inner })
        }

        /// Renders a sliced and/or reordered subset of zero-based page indices from HTML directly to PDF bytes.
        ///
        /// # Errors
        /// Throws a JS `Error` string if layout, page indexing, or PDF emission fails.
        #[wasm_bindgen(js_name = renderPages)]
        pub fn render_pages(
            &self,
            html: &str,
            extra_css: Vec<String>,
            page_indices: &[usize],
        ) -> Result<Vec<u8>, JsValue> {
            self.inner
                .render_html_pages(html, extra_css, page_indices)
                .map_err(|msg| JsValue::from_str(&msg))
        }

        /// Renders and merges multiple HTML documents into a single deterministic PDF.
        ///
        /// # Errors
        /// Throws a JS `Error` string if merging or rendering fails.
        #[wasm_bindgen(js_name = mergeHtmls)]
        #[allow(clippy::needless_pass_by_value)]
        pub fn merge_htmls(
            &self,
            htmls: Vec<String>,
            extra_css: Vec<String>,
        ) -> Result<Vec<u8>, JsValue> {
            self.inner
                .merge_htmls(&htmls, extra_css)
                .map_err(|msg| JsValue::from_str(&msg))
        }

        /// Renders an HTML string (with optional extra CSS) and returns both PDF bytes and stats.
        ///
        /// # Errors
        /// Throws a JS `Error` string if rendering fails or exceeds resource limits.
        #[wasm_bindgen(js_name = renderHtmlProfiled)]
        pub fn render_html_profiled(
            &self,
            html: &str,
            extra_css: Vec<String>,
        ) -> Result<WasmRenderResult, JsValue> {
            let (pdf, profile) = self
                .inner
                .render_profiled(html, extra_css)
                .map_err(|msg| JsValue::from_str(&msg))?;
            Ok(WasmRenderResult {
                pdf,
                pages: profile.pages,
                dom_nodes: profile.dom_nodes,
                pdf_bytes: profile.pdf_bytes,
            })
        }
    }

    /// Convenience one-shot HTML-to-PDF renderer (suitable when HTML embeds `@font-face`
    /// `data:` URIs or renders pure CSS/SVG graphics).
    ///
    /// # Errors
    /// Throws a JS `Error` string if rendering fails or exceeds default resource limits.
    #[wasm_bindgen]
    pub fn render(html: &str) -> Result<Vec<u8>, JsValue> {
        let engine = CoreWasmEngine::new();
        let (pdf, _) = engine
            .render_profiled(html, Vec::new())
            .map_err(|msg| JsValue::from_str(&msg))?;
        Ok(pdf)
    }

    /// Returns the `charta-wasm` crate version string.
    #[wasm_bindgen]
    #[must_use]
    pub fn version() -> String {
        env!("CARGO_PKG_VERSION").to_string()
    }
}

#[cfg(feature = "js")]
pub use js_api::{ChartaEngine, WasmDocument, WasmRenderResult, render, version};

#[cfg(feature = "raw-abi")]
#[allow(unsafe_code)]
mod raw_abi {
    use std::alloc::{Layout, alloc, dealloc};
    use std::slice;

    use super::CoreWasmEngine;

    /// Opaque result buffer returned by [`charta_engine_render_html`].
    pub struct RawRenderResult {
        is_ok: bool,
        data: Vec<u8>,
        pages: usize,
        dom_nodes: usize,
    }

    /// Allocates a linear-memory byte buffer of length `len` for passing inputs from the host.
    #[unsafe(no_mangle)]
    pub extern "C" fn charta_alloc(len: usize) -> *mut u8 {
        if len == 0 {
            return std::ptr::dangling_mut();
        }
        let Ok(layout) = Layout::from_size_align(len, 1) else {
            return std::ptr::null_mut();
        };
        // SAFETY: `len > 0` and alignment is 1, so `layout` has non-zero valid size.
        unsafe { alloc(layout) }
    }

    /// Frees a buffer previously returned by [`charta_alloc`].
    ///
    /// # Safety
    /// `ptr` and `len` must match a live allocation from [`charta_alloc`].
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn charta_free(ptr: *mut u8, len: usize) {
        if ptr.is_null() || len == 0 {
            return;
        }
        if let Ok(layout) = Layout::from_size_align(len, 1) {
            // SAFETY: Caller guarantees `ptr`/`len` came from `charta_alloc`.
            unsafe { dealloc(ptr, layout) };
        }
    }

    /// Creates a new heap-allocated [`CoreWasmEngine`] handle.
    #[unsafe(no_mangle)]
    pub extern "C" fn charta_engine_new() -> *mut CoreWasmEngine {
        Box::into_raw(Box::new(CoreWasmEngine::new()))
    }

    /// Destroys a [`CoreWasmEngine`] handle previously returned by [`charta_engine_new`].
    ///
    /// # Safety
    /// `engine` must be null or a valid pointer returned by [`charta_engine_new`].
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn charta_engine_free(engine: *mut CoreWasmEngine) {
        if !engine.is_null() {
            // SAFETY: Caller transfers ownership of `Box<CoreWasmEngine>`.
            drop(unsafe { Box::from_raw(engine) });
        }
    }

    /// Registers a font file (`.ttf`, `.otf`, `.ttc`, `.woff`, `.woff2`) from linear memory.
    ///
    /// # Safety
    /// `engine` must be a live engine pointer and `data_ptr[..data_len]` must be readable bytes.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn charta_engine_register_font(
        engine: *mut CoreWasmEngine,
        data_ptr: *const u8,
        data_len: usize,
    ) {
        if engine.is_null() || data_ptr.is_null() || data_len == 0 {
            return;
        }
        // SAFETY: Validated non-null pointers and non-zero slice length from host.
        let engine = unsafe { &*engine };
        let bytes = unsafe { slice::from_raw_parts(data_ptr, data_len) };
        engine.register_font(bytes.to_vec());
    }

    /// Registers a font file under an explicit UTF-8 CSS `font-family` alias name.
    ///
    /// # Safety
    /// `engine` must be a live pointer, and data/family slices must be valid readable memory.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn charta_engine_register_font_with_family(
        engine: *mut CoreWasmEngine,
        data_ptr: *const u8,
        data_len: usize,
        family_ptr: *const u8,
        family_len: usize,
    ) {
        if engine.is_null() || data_ptr.is_null() || data_len == 0 {
            return;
        }
        // SAFETY: Validated non-null pointers and slice bounds from host.
        let engine = unsafe { &*engine };
        let bytes = unsafe { slice::from_raw_parts(data_ptr, data_len) };
        let family = if family_ptr.is_null() || family_len == 0 {
            None
        } else {
            let fam_bytes = unsafe { slice::from_raw_parts(family_ptr, family_len) };
            std::str::from_utf8(fam_bytes).ok()
        };
        engine.register_font_with_family(bytes.to_vec(), family);
    }

    /// Updates resource limits on a [`CoreWasmEngine`].
    ///
    /// # Safety
    /// `engine` must be null or a live engine pointer.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn charta_engine_set_limits(
        engine: *mut CoreWasmEngine,
        max_dom_nodes: usize,
        max_pages: usize,
        max_nesting_depth: usize,
    ) {
        if engine.is_null() {
            return;
        }
        // SAFETY: Validated non-null exclusive engine pointer.
        let engine = unsafe { &mut *engine };
        engine.set_limits(max_dom_nodes, max_pages, max_nesting_depth);
    }

    /// Sets target PDF standard on a [`CoreWasmEngine`]:
    /// `0` = Standard, `1` = Tagged, `2` = PDF/UA-1, `3` = PDF/A-2b, `4` = PDF/A-2a,
    /// `5` = PDF/A-3b, `6` = PDF/A-3a, `7` = PDF/A-4, `8` = PDF/A-4f, `9` = PDF/A-4e.
    ///
    /// # Safety
    /// `engine` must be null or a live engine pointer.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn charta_engine_set_pdf_standard(
        engine: *mut CoreWasmEngine,
        standard_code: u32,
    ) {
        if engine.is_null() {
            return;
        }
        // SAFETY: Validated non-null exclusive engine pointer.
        let engine = unsafe { &mut *engine };
        let standard = match standard_code {
            1 => super::PdfStandard::Tagged,
            2 => super::PdfStandard::PdfUa1,
            3 => super::PdfStandard::PdfA2b,
            4 => super::PdfStandard::PdfA2a,
            5 => super::PdfStandard::PdfA3b,
            6 => super::PdfStandard::PdfA3a,
            7 => super::PdfStandard::PdfA4,
            8 => super::PdfStandard::PdfA4f,
            9 => super::PdfStandard::PdfA4e,
            _ => super::PdfStandard::Standard,
        };
        engine.set_pdf_standard(standard);
    }

    /// Renders a UTF-8 HTML document into an opaque [`RawRenderResult`].
    ///
    /// # Safety
    /// `engine` must be a live engine pointer and `html_ptr[..html_len]` must be readable bytes.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn charta_engine_render_html(
        engine: *mut CoreWasmEngine,
        html_ptr: *const u8,
        html_len: usize,
    ) -> *mut RawRenderResult {
        if engine.is_null() {
            return Box::into_raw(Box::new(RawRenderResult {
                is_ok: false,
                data: b"null engine pointer".to_vec(),
                pages: 0,
                dom_nodes: 0,
            }));
        }
        // SAFETY: Validated non-null engine pointer and readable HTML byte slice.
        let engine = unsafe { &*engine };
        let html_bytes = if html_ptr.is_null() || html_len == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(html_ptr, html_len) }
        };

        let result = match std::str::from_utf8(html_bytes) {
            Ok(html) => match engine.render_profiled(html, Vec::new()) {
                Ok((pdf, profile)) => RawRenderResult {
                    is_ok: true,
                    data: pdf,
                    pages: profile.pages,
                    dom_nodes: profile.dom_nodes,
                },
                Err(msg) => RawRenderResult {
                    is_ok: false,
                    data: msg.into_bytes(),
                    pages: 0,
                    dom_nodes: 0,
                },
            },
            Err(err) => RawRenderResult {
                is_ok: false,
                data: format!("invalid UTF-8 HTML: {err}").into_bytes(),
                pages: 0,
                dom_nodes: 0,
            },
        };
        Box::into_raw(Box::new(result))
    }

    /// Returns `1` if rendering succeeded (data holds PDF bytes) or `0` on error (UTF-8 message).
    ///
    /// # Safety
    /// `res` must be null or a valid pointer returned by [`charta_engine_render_html`].
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn charta_result_is_ok(res: *const RawRenderResult) -> u32 {
        if res.is_null() {
            return 0;
        }
        // SAFETY: Validated non-null result pointer.
        u32::from(unsafe { (*res).is_ok })
    }

    /// Returns a pointer to the output PDF bytes (or UTF-8 error message if `!is_ok`).
    ///
    /// # Safety
    /// `res` must be null or a valid pointer returned by [`charta_engine_render_html`].
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn charta_result_data_ptr(res: *const RawRenderResult) -> *const u8 {
        if res.is_null() {
            return std::ptr::null();
        }
        // SAFETY: Validated non-null result pointer.
        unsafe { (*res).data.as_ptr() }
    }

    /// Returns the length in bytes of the output PDF buffer (or UTF-8 error message).
    ///
    /// # Safety
    /// `res` must be null or a valid pointer returned by [`charta_engine_render_html`].
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn charta_result_data_len(res: *const RawRenderResult) -> usize {
        if res.is_null() {
            return 0;
        }
        // SAFETY: Validated non-null result pointer.
        unsafe { (*res).data.len() }
    }

    /// Returns the total rendered page count on success.
    ///
    /// # Safety
    /// `res` must be null or a valid pointer returned by [`charta_engine_render_html`].
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn charta_result_pages(res: *const RawRenderResult) -> usize {
        if res.is_null() {
            return 0;
        }
        // SAFETY: Validated non-null result pointer.
        unsafe { (*res).pages }
    }

    /// Returns the total parsed DOM node count on success.
    ///
    /// # Safety
    /// `res` must be null or a valid pointer returned by [`charta_engine_render_html`].
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn charta_result_dom_nodes(res: *const RawRenderResult) -> usize {
        if res.is_null() {
            return 0;
        }
        // SAFETY: Validated non-null result pointer.
        unsafe { (*res).dom_nodes }
    }

    /// Frees a [`RawRenderResult`] returned by [`charta_engine_render_html`].
    ///
    /// # Safety
    /// `res` must be null or a valid pointer returned by [`charta_engine_render_html`].
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn charta_result_free(res: *mut RawRenderResult) {
        if !res.is_null() {
            // SAFETY: Caller transfers ownership of `Box<RawRenderResult>`.
            drop(unsafe { Box::from_raw(res) });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_wasm_engine_renders_box_and_enforces_limits() {
        let mut engine = CoreWasmEngine::new();
        engine.set_default_page_size(595.28, 841.89);
        engine.set_default_margins(36.0, 36.0, 36.0, 36.0);
        let (pdf, profile) = engine
            .render_profiled(
                "<div style='width:100pt;height:40pt;background:#1d4ed8;'></div>",
                vec![String::from("@page { size: A4; }")],
            )
            .unwrap();
        assert!(pdf.starts_with(b"%PDF-1."));
        assert!(pdf.ends_with(b"%%EOF") || pdf.ends_with(b"%%EOF\n"));
        assert_eq!(profile.pages, 1);

        engine.set_limits(3, 10, 32);
        let err = engine
            .render_profiled("<div><p>a</p><p>b</p><p>c</p></div>", Vec::new())
            .unwrap_err();
        assert!(
            err.contains("DOM node budget") || err.contains("budget"),
            "unexpected error: {err}"
        );
    }

    #[cfg(feature = "raw-abi")]
    #[test]
    #[allow(unsafe_code)]
    fn raw_abi_lifecycle_and_error_reporting_work() {
        use raw_abi::*;

        let engine = charta_engine_new();
        assert!(!engine.is_null());

        let html = b"<div style='width:80pt;height:20pt;background:#0f172a;'></div>";
        let buf = charta_alloc(html.len());
        assert!(!buf.is_null());
        // SAFETY: `buf` was allocated with `html.len()` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(html.as_ptr(), buf, html.len());
            let res = charta_engine_render_html(engine, buf, html.len());
            charta_free(buf, html.len());

            assert_eq!(charta_result_is_ok(res), 1);
            assert_eq!(charta_result_pages(res), 1);
            let len = charta_result_data_len(res);
            let ptr = charta_result_data_ptr(res);
            let pdf = std::slice::from_raw_parts(ptr, len);
            assert!(pdf.starts_with(b"%PDF-1."));
            charta_result_free(res);

            charta_engine_set_limits(engine, 2, 5, 16);
            let bad_html = b"<div><p>a</p><p>b</p><p>c</p></div>";
            let err_res = charta_engine_render_html(engine, bad_html.as_ptr(), bad_html.len());
            assert_eq!(charta_result_is_ok(err_res), 0);
            let err_len = charta_result_data_len(err_res);
            let err_ptr = charta_result_data_ptr(err_res);
            let msg = std::str::from_utf8(std::slice::from_raw_parts(err_ptr, err_len)).unwrap();
            assert!(msg.contains("budget"));
            charta_result_free(err_res);
            charta_engine_free(engine);
        }
    }

    #[test]
    fn core_wasm_engine_supports_pdf_ua1_and_metadata() {
        let mut engine = CoreWasmEngine::new();
        engine.set_pdf_standard(PdfStandard::PdfUa1);
        engine.set_metadata(
            Some(String::from("WASM Accessible Doc")),
            Some(String::from("en-US")),
            Some(String::from("Generated in WebAssembly")),
            Some(String::from("Charta")),
        );
        let (pdf1, _) = engine
            .render_profiled(
                "<div style='width:100pt;height:40pt;background:#1d4ed8;'></div>",
                Vec::new(),
            )
            .unwrap();
        let (pdf2, _) = engine
            .render_profiled(
                "<div style='width:100pt;height:40pt;background:#1d4ed8;'></div>",
                Vec::new(),
            )
            .unwrap();
        assert_eq!(pdf1, pdf2);
        let lossy = String::from_utf8_lossy(&pdf1);
        assert!(lossy.contains("pdfuaid:part>1</pdfuaid:part"));
        assert!(lossy.contains("/StructTreeRoot"));
        assert!(lossy.contains("WASM Accessible Doc"));
    }

    #[test]
    fn core_wasm_engine_document_slicing_merging_and_pdf_a4() {
        let mut engine = CoreWasmEngine::new();
        engine.set_pdf_standard(PdfStandard::PdfA4);
        engine.set_creation_date(Some(PdfDateTime::utc(2026, 12, 23, 12, 0, 0)));
        let html = "<div style='width:80pt;height:20pt;background:#1d4ed8;'></div><div style='break-before:page;width:80pt;height:20pt;background:#dc2626;'></div>";

        let doc = engine.layout_document(html, Vec::new()).unwrap();
        assert_eq!(doc.page_count(), 2);
        let sliced = engine.render_html_pages(html, Vec::new(), &[1]).unwrap();
        assert!(sliced.starts_with(b"%PDF-2.0"));
        assert!(String::from_utf8_lossy(&sliced).contains("/Count 1"));

        let merged = engine
            .merge_htmls(
                &[
                    String::from("<div style='width:50pt;height:20pt;background:#111;'></div>"),
                    String::from("<div style='width:50pt;height:20pt;background:#222;'></div>"),
                ],
                Vec::new(),
            )
            .unwrap();
        assert!(merged.starts_with(b"%PDF-2.0"));
        assert!(String::from_utf8_lossy(&merged).contains("/Count 2"));
    }

    #[test]
    fn cross_arch_reference_pdf_matches_when_provided() {
        let Ok(ref_path) = std::env::var("CHARTA_WASM_REF_PDF") else {
            return;
        };
        let Ok(html_path) = std::env::var("CHARTA_WASM_REF_HTML") else {
            return;
        };
        let Ok(font_path) = std::env::var("CHARTA_WASM_REF_FONT") else {
            return;
        };
        let wasm_pdf = std::fs::read(&ref_path).expect("read wasm reference pdf");
        let html = std::fs::read_to_string(&html_path).expect("read sample html");
        let font = std::fs::read(&font_path).expect("read sample font");

        let engine = CoreWasmEngine::new();
        engine.register_font(font);
        let (native_pdf, _) = engine.render_profiled(&html, Vec::new()).unwrap();
        assert_eq!(
            native_pdf, wasm_pdf,
            "native x86_64 PDF bytes must match wasm32-unknown-unknown PDF bytes identically"
        );
    }
}
