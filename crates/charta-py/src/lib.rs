//! PyO3 native extension module (`charta._charta`) wrapping the pure-Rust Charta engine.
//!
//! All heavy parsing, CSS cascade, Rayon-parallel layout, painting, and PDF serialization
//! run with the Python GIL detached (`py.detach(...)`) inside the `#![forbid(unsafe_code)]`
//! core `charta` crate.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use charta_pdf::{
    AttachmentRelationship, BookmarkItem, Document, MemoryResourceLoader, OverlayMode, PageInfo,
    PdfAttachment, PdfDateTime, PdfMetadata, PdfStandard, RenderOptions, ResourceKind,
    ResourceLimits, ResourceLoader, TextDirection,
};
use pyo3::create_exception;
use pyo3::exceptions::{PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict};

create_exception!(_charta, PyChartaError, PyRuntimeError);

fn default_engine() -> &'static Arc<charta_pdf::Engine> {
    static ENGINE: OnceLock<Arc<charta_pdf::Engine>> = OnceLock::new();
    ENGINE.get_or_init(|| Arc::new(charta_pdf::Engine::new()))
}

fn to_py_err(err: charta_pdf::ChartaError) -> PyErr {
    PyChartaError::new_err(err.to_string())
}

fn parse_pdf_standard(raw: Option<&str>) -> PyResult<PdfStandard> {
    match raw {
        None => Ok(PdfStandard::Standard),
        Some(s) => PdfStandard::parse(s).ok_or_else(|| {
            PyValueError::new_err(format!(
                "unsupported pdf_standard {s:?}; expected 'standard', 'tagged', 'pdf/ua-1', 'pdf/a-2b', 'pdf/a-2a', 'pdf/a-3b', 'pdf/a-3a', 'pdf/a-4', 'pdf/a-4f', or 'pdf/a-4e'"
            ))
        }),
    }
}

/// Read-only metadata summary for a single paginated page in a [`PyDocument`].
#[pyclass(name = "Page", frozen, from_py_object)]
#[derive(Clone)]
struct PyPage {
    index: usize,
    page_number: usize,
    width: f32,
    height: f32,
    page_name: Option<String>,
    is_blank: bool,
    margin: (f32, f32, f32, f32),
    content_bounds: (f32, f32, f32, f32),
    fragment_count: usize,
}

impl From<&PageInfo> for PyPage {
    fn from(info: &PageInfo) -> Self {
        Self {
            index: info.index,
            page_number: info.page_number,
            width: info.width,
            height: info.height,
            page_name: info.page_name.clone(),
            is_blank: info.is_blank,
            margin: (
                info.margin.top.raw(),
                info.margin.right.raw(),
                info.margin.bottom.raw(),
                info.margin.left.raw(),
            ),
            content_bounds: (
                info.content_bounds.x.raw(),
                info.content_bounds.y.raw(),
                info.content_bounds.width.raw(),
                info.content_bounds.height.raw(),
            ),
            fragment_count: info.fragment_bounds.len(),
        }
    }
}

#[pymethods]
impl PyPage {
    #[getter]
    fn index(&self) -> usize {
        self.index
    }

    #[getter]
    fn page_number(&self) -> usize {
        self.page_number
    }

    #[getter]
    fn width(&self) -> f32 {
        self.width
    }

    #[getter]
    fn height(&self) -> f32 {
        self.height
    }

    #[getter]
    fn page_name(&self) -> Option<&str> {
        self.page_name.as_deref()
    }

    #[getter]
    fn is_blank(&self) -> bool {
        self.is_blank
    }

    #[getter]
    fn margin(&self) -> (f32, f32, f32, f32) {
        self.margin
    }

    #[getter]
    fn content_bounds(&self) -> (f32, f32, f32, f32) {
        self.content_bounds
    }

    #[getter]
    fn fragment_count(&self) -> usize {
        self.fragment_count
    }

    fn __repr__(&self) -> String {
        format!(
            "Page(index={}, width={:.2}, height={:.2})",
            self.index, self.width, self.height
        )
    }
}

/// Read-only outline bookmark entry inside a [`PyDocument`].
#[pyclass(name = "Bookmark", frozen, from_py_object)]
#[derive(Clone)]
struct PyBookmark {
    title: String,
    level: u8,
    page_index: usize,
    x: f32,
    y: f32,
    open: bool,
}

impl From<&BookmarkItem> for PyBookmark {
    fn from(bm: &BookmarkItem) -> Self {
        Self {
            title: bm.title.clone(),
            level: bm.level,
            page_index: bm.page_index,
            x: bm.x.raw(),
            y: bm.y.raw(),
            open: bm.open,
        }
    }
}

#[pymethods]
impl PyBookmark {
    #[getter]
    fn title(&self) -> &str {
        &self.title
    }

    #[getter]
    fn level(&self) -> u8 {
        self.level
    }

    #[getter]
    fn page_index(&self) -> usize {
        self.page_index
    }

    #[getter]
    fn x(&self) -> f32 {
        self.x
    }

    #[getter]
    fn y(&self) -> f32 {
        self.y
    }

    #[getter]
    fn open(&self) -> bool {
        self.open
    }

    fn __repr__(&self) -> String {
        format!(
            "Bookmark(level={}, page_index={}, title={:?})",
            self.level, self.page_index, self.title
        )
    }
}

#[derive(FromPyObject)]
enum PyPageSelector {
    Page(PyPage),
    Index(usize),
}

/// Laid-out multi-page Charta document supporting inspection, slicing, merging, and PDF export.
#[pyclass(name = "Document", frozen, from_py_object)]
#[derive(Clone)]
struct PyDocument {
    inner: Arc<Document>,
}

#[pymethods]
impl PyDocument {
    #[getter]
    fn page_count(&self) -> usize {
        self.inner.page_count()
    }

    #[getter]
    fn pages(&self) -> Vec<PyPage> {
        self.inner.pages().iter().map(PyPage::from).collect()
    }

    #[getter]
    fn bookmarks(&self) -> Vec<PyBookmark> {
        self.inner
            .bookmarks()
            .iter()
            .map(PyBookmark::from)
            .collect()
    }

    #[getter]
    fn pdf_standard(&self) -> &'static str {
        self.inner.pdf_standard().as_str()
    }

    #[getter]
    fn metadata<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let meta = self.inner.metadata();
        let dict = PyDict::new(py);
        dict.set_item("title", self.inner.title())?;
        dict.set_item("description", meta.description.as_deref())?;
        dict.set_item("authors", &meta.authors)?;
        dict.set_item("keywords", &meta.keywords)?;
        dict.set_item("language", meta.language.as_deref())?;
        dict.set_item("creator", meta.creator.as_deref())?;
        let dir = meta.text_direction.map(|d| match d {
            TextDirection::LeftToRight => "ltr",
            TextDirection::RightToLeft => "rtl",
        });
        dict.set_item("text_direction", dir)?;
        Ok(dict)
    }

    #[pyo3(signature = (pages = None))]
    fn copy(&self, py: Python<'_>, pages: Option<Vec<PyPageSelector>>) -> PyResult<Self> {
        let indices: Vec<usize> = match pages {
            None => (0..self.inner.page_count()).collect(),
            Some(items) => items
                .into_iter()
                .map(|item| match item {
                    PyPageSelector::Page(p) => p.index,
                    PyPageSelector::Index(i) => i,
                })
                .collect(),
        };
        let doc = Arc::clone(&self.inner);
        let sliced = py
            .detach(move || doc.slice_pages(&indices))
            .map_err(to_py_err)?;
        Ok(Self {
            inner: Arc::new(sliced),
        })
    }

    fn to_pdf<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        let doc = Arc::clone(&self.inner);
        let pdf = py.detach(move || doc.to_pdf()).map_err(to_py_err)?;
        Ok(PyBytes::new(py, &pdf))
    }

    #[staticmethod]
    fn merge(py: Python<'_>, docs: Vec<PyDocument>) -> PyResult<Self> {
        let merged = py
            .detach(move || {
                let refs: Vec<&Document> = docs.iter().map(|d| d.inner.as_ref()).collect();
                Document::merge(&refs)
            })
            .map_err(to_py_err)?;
        Ok(Self {
            inner: Arc::new(merged),
        })
    }

    #[pyo3(signature = (overlay, *, background = false))]
    fn overlay(&self, py: Python<'_>, overlay: &Self, background: bool) -> PyResult<Self> {
        let base = Arc::clone(&self.inner);
        let ov = Arc::clone(&overlay.inner);
        let mode = if background {
            OverlayMode::Background
        } else {
            OverlayMode::Foreground
        };
        let stamped = py
            .detach(move || base.overlay(&ov, mode))
            .map_err(to_py_err)?;
        Ok(Self {
            inner: Arc::new(stamped),
        })
    }

    fn __repr__(&self) -> String {
        format!(
            "Document(pages={}, bookmarks={}, standard={:?})",
            self.inner.page_count(),
            self.inner.bookmarks().len(),
            self.inner.pdf_standard().as_str()
        )
    }
}

/// An embedded file attachment for PDF 1.7 / PDF/A-3b (including Factur-X / ZUGFeRD XML).
#[pyclass(name = "Attachment", frozen, from_py_object)]
#[derive(Clone)]
struct PyAttachment {
    inner: PdfAttachment,
}

#[pymethods]
impl PyAttachment {
    #[new]
    #[pyo3(signature = (filename, data, *, mime_type = None, description = None, relationship = None, modification_date = None))]
    fn new(
        filename: String,
        data: &[u8],
        mime_type: Option<String>,
        description: Option<String>,
        relationship: Option<String>,
        modification_date: Option<String>,
    ) -> PyResult<Self> {
        let rel = match relationship.as_deref() {
            None | Some("") => AttachmentRelationship::Unspecified,
            Some(r) => AttachmentRelationship::parse(r).ok_or_else(|| {
                PyValueError::new_err(format!(
                    "unsupported attachment relationship {r:?}; expected 'source', 'data', 'alternative', 'supplement', or 'unspecified'"
                ))
            })?,
        };
        let mod_date = match modification_date.as_deref() {
            None | Some("") => None,
            Some(raw) => Some(PdfDateTime::parse_iso8601(raw).ok_or_else(|| {
                PyValueError::new_err(format!("invalid ISO 8601 modification_date {raw:?}"))
            })?),
        };
        let mut att = PdfAttachment::new(filename, data.to_vec()).with_relationship(rel);
        if let Some(m) = mime_type {
            att = att.with_mime_type(m);
        }
        if let Some(d) = description {
            att = att.with_description(d);
        }
        if let Some(dt) = mod_date {
            att = att.with_modification_date(dt);
        }
        Ok(Self { inner: att })
    }

    #[staticmethod]
    fn factur_x(xml: &[u8]) -> Self {
        Self {
            inner: PdfAttachment::factur_x(xml.to_vec()),
        }
    }

    #[staticmethod]
    fn zugferd(xml: &[u8]) -> Self {
        Self {
            inner: PdfAttachment::zugferd(xml.to_vec()),
        }
    }

    #[getter]
    fn filename(&self) -> &str {
        &self.inner.filename
    }

    #[getter]
    fn mime_type(&self) -> Option<&str> {
        self.inner.mime_type.as_deref()
    }

    #[getter]
    fn description(&self) -> Option<&str> {
        self.inner.description.as_deref()
    }
}

struct PyCompositeResourceLoader {
    memory: Option<MemoryResourceLoader>,
    fetcher: Option<Py<PyAny>>,
}

fn extract_py_bytes(obj: &Bound<'_, PyAny>) -> Option<Vec<u8>> {
    if obj.is_none() {
        return None;
    }
    if let Ok(bytes) = obj.extract::<Vec<u8>>() {
        return Some(bytes);
    }
    if let Ok(text) = obj.extract::<String>() {
        return Some(text.into_bytes());
    }
    if let Ok(dict) = obj.cast::<PyDict>() {
        if let Ok(Some(val)) = dict.get_item("string") {
            if let Ok(bytes) = val.extract::<Vec<u8>>() {
                return Some(bytes);
            }
            if let Ok(text) = val.extract::<String>() {
                return Some(text.into_bytes());
            }
        }
        if let Ok(Some(file_obj)) = dict.get_item("file_obj")
            && let Ok(read_val) = file_obj.call_method0("read")
        {
            if let Ok(bytes) = read_val.extract::<Vec<u8>>() {
                return Some(bytes);
            }
            if let Ok(text) = read_val.extract::<String>() {
                return Some(text.into_bytes());
            }
        }
        return None;
    }
    if let Ok(read_val) = obj.call_method0("read") {
        if let Ok(bytes) = read_val.extract::<Vec<u8>>() {
            return Some(bytes);
        }
        if let Ok(text) = read_val.extract::<String>() {
            return Some(text.into_bytes());
        }
    }
    None
}

impl ResourceLoader for PyCompositeResourceLoader {
    fn load(&self, kind: ResourceKind, url: &str) -> Option<Vec<u8>> {
        if let Some(mem) = &self.memory
            && let Some(bytes) = mem.load(kind, url)
        {
            return Some(bytes);
        }
        let fetcher = self.fetcher.as_ref()?;
        Python::attach(|py| {
            let result = fetcher.call1(py, (url,)).ok()?;
            extract_py_bytes(result.bind(py))
        })
    }
}

fn build_resource_loader(
    py: Python<'_>,
    resources: Option<Bound<'_, PyDict>>,
    url_fetcher: Option<Py<PyAny>>,
) -> PyResult<Option<Arc<dyn ResourceLoader>>> {
    let memory = if let Some(dict) = resources {
        let mut loader = MemoryResourceLoader::new();
        for (k, v) in dict.iter() {
            let url = k.extract::<String>()?;
            let data = if let Ok(bytes) = v.extract::<Vec<u8>>() {
                bytes
            } else if let Ok(text) = v.extract::<String>() {
                text.into_bytes()
            } else {
                return Err(PyTypeError::new_err(format!(
                    "resource value for {url:?} must be bytes or str"
                )));
            };
            loader.insert(url, data);
        }
        if loader.is_empty() {
            None
        } else {
            Some(loader)
        }
    } else {
        None
    };

    let fetcher = if let Some(callable) = url_fetcher {
        if !callable.bind(py).is_callable() {
            return Err(PyTypeError::new_err("url_fetcher must be callable"));
        }
        Some(callable)
    } else {
        None
    };

    match (memory, fetcher) {
        (None, None) => Ok(None),
        (Some(mem), None) => Ok(Some(Arc::new(mem))),
        (memory, fetcher) => Ok(Some(Arc::new(PyCompositeResourceLoader {
            memory,
            fetcher,
        }))),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_options(
    py: Python<'_>,
    base_limits: ResourceLimits,
    base_dir: Option<String>,
    stylesheets: Option<Vec<String>>,
    max_dom_nodes: Option<usize>,
    max_pages: Option<usize>,
    max_nesting_depth: Option<usize>,
    pdf_standard: Option<String>,
    title: Option<String>,
    language: Option<String>,
    author: Option<String>,
    description: Option<String>,
    creation_date: Option<String>,
    attachments: Option<Vec<PyAttachment>>,
    resources: Option<Bound<'_, PyDict>>,
    url_fetcher: Option<Py<PyAny>>,
) -> PyResult<RenderOptions> {
    let standard = parse_pdf_standard(pdf_standard.as_deref())?;
    let parsed_date = match creation_date.as_deref() {
        None | Some("") => None,
        Some(raw) => Some(PdfDateTime::parse_iso8601(raw).ok_or_else(|| {
            PyValueError::new_err(format!("invalid ISO 8601 creation_date {raw:?}"))
        })?),
    };
    let resource_loader = build_resource_loader(py, resources, url_fetcher)?;
    let metadata = PdfMetadata {
        title,
        language,
        authors: author.into_iter().filter(|s| !s.is_empty()).collect(),
        description,
        ..PdfMetadata::default()
    };
    Ok(RenderOptions {
        limits: ResourceLimits {
            max_dom_nodes: max_dom_nodes.unwrap_or(base_limits.max_dom_nodes),
            max_pages: max_pages.unwrap_or(base_limits.max_pages),
            max_nesting_depth: max_nesting_depth.unwrap_or(base_limits.max_nesting_depth),
        },
        base_dir: base_dir.map(PathBuf::from),
        resource_loader,
        extra_stylesheets: stylesheets.unwrap_or_default(),
        pdf_standard: standard,
        metadata,
        creation_date: parsed_date,
        attachments: attachments
            .unwrap_or_default()
            .into_iter()
            .map(|a| a.inner)
            .collect(),
        ..RenderOptions::default()
    })
}

/// Microsecond-resolution pipeline profile returned by `Engine.render_profiled`.
#[pyclass(name = "RenderProfile", frozen, from_py_object)]
#[derive(Clone)]
struct PyRenderProfile {
    inner: charta_pdf::RenderProfile,
}

#[pymethods]
impl PyRenderProfile {
    #[getter]
    fn total_ms(&self) -> f64 {
        self.inner.total_us as f64 / 1000.0
    }

    #[getter]
    fn dom_parse_ms(&self) -> f64 {
        self.inner.dom_parse_us as f64 / 1000.0
    }

    #[getter]
    fn css_parse_ms(&self) -> f64 {
        self.inner.css_parse_us as f64 / 1000.0
    }

    #[getter]
    fn css_cascade_ms(&self) -> f64 {
        self.inner.css_cascade_us as f64 / 1000.0
    }

    #[getter]
    fn layout_ms(&self) -> f64 {
        self.inner.layout.total_us as f64 / 1000.0
    }

    #[getter]
    fn paint_ms(&self) -> f64 {
        self.inner.paint_us as f64 / 1000.0
    }

    #[getter]
    fn pdf_emit_ms(&self) -> f64 {
        self.inner.pdf_emit_us as f64 / 1000.0
    }

    #[getter]
    fn dom_nodes(&self) -> usize {
        self.inner.dom_nodes
    }

    #[getter]
    fn pages(&self) -> usize {
        self.inner.pages
    }

    #[getter]
    fn pdf_bytes(&self) -> usize {
        self.inner.pdf_bytes
    }

    fn summary(&self) -> String {
        self.inner.format_summary()
    }

    fn folded_stacks(&self) -> String {
        self.inner.to_folded_stacks()
    }

    #[pyo3(signature = (title = "Charta Flamegraph"))]
    fn flamegraph_svg(&self, title: &str) -> String {
        self.inner.to_flamegraph_svg(title)
    }

    fn __repr__(&self) -> String {
        format!(
            "RenderProfile(total_ms={:.2}, pages={}, dom_nodes={}, pdf_bytes={})",
            self.total_ms(),
            self.inner.pages,
            self.inner.dom_nodes,
            self.inner.pdf_bytes
        )
    }
}

/// Reusable, thread-safe Charta rendering engine with shared system & custom font caches.
#[pyclass(name = "Engine", frozen)]
struct PyEngine {
    inner: Arc<charta_pdf::Engine>,
    default_limits: ResourceLimits,
}

#[pymethods]
impl PyEngine {
    #[new]
    #[pyo3(signature = (*, max_dom_nodes = None, max_pages = None, max_nesting_depth = None))]
    fn new(
        py: Python<'_>,
        max_dom_nodes: Option<usize>,
        max_pages: Option<usize>,
        max_nesting_depth: Option<usize>,
    ) -> Self {
        let mut limits = ResourceLimits::default();
        if let Some(n) = max_dom_nodes {
            limits.max_dom_nodes = n;
        }
        if let Some(p) = max_pages {
            limits.max_pages = p;
        }
        if let Some(d) = max_nesting_depth {
            limits.max_nesting_depth = d;
        }
        let opts = RenderOptions {
            limits,
            ..RenderOptions::default()
        };
        let inner = py.detach(|| Arc::new(charta_pdf::Engine::with_options(opts)));
        Self {
            inner,
            default_limits: limits,
        }
    }

    /// Registers an in-memory OpenType/TrueType/WOFF/WOFF2 font file (`.ttf`, `.otf`, `.ttc`,
    /// `.woff`, `.woff2`), optionally overriding its CSS `font-family` alias name.
    #[pyo3(signature = (data, *, family_name = None))]
    fn register_font(&self, py: Python<'_>, data: &[u8], family_name: Option<String>) {
        let owned = data.to_vec();
        let engine = Arc::clone(&self.inner);
        py.detach(move || engine.register_font_with_family(owned, family_name.as_deref()));
    }

    /// Renders an HTML string into deterministic PDF bytes with the GIL released.
    #[pyo3(signature = (html, *, base_dir = None, stylesheets = None, max_dom_nodes = None, max_pages = None, max_nesting_depth = None, pdf_standard = None, title = None, language = None, author = None, description = None, creation_date = None, attachments = None, resources = None, url_fetcher = None))]
    #[allow(clippy::too_many_arguments)]
    fn render<'py>(
        &self,
        py: Python<'py>,
        html: &str,
        base_dir: Option<String>,
        stylesheets: Option<Vec<String>>,
        max_dom_nodes: Option<usize>,
        max_pages: Option<usize>,
        max_nesting_depth: Option<usize>,
        pdf_standard: Option<String>,
        title: Option<String>,
        language: Option<String>,
        author: Option<String>,
        description: Option<String>,
        creation_date: Option<String>,
        attachments: Option<Vec<PyAttachment>>,
        resources: Option<Bound<'py, PyDict>>,
        url_fetcher: Option<Py<PyAny>>,
    ) -> PyResult<Bound<'py, PyBytes>> {
        let opts = build_options(
            py,
            self.default_limits,
            base_dir,
            stylesheets,
            max_dom_nodes,
            max_pages,
            max_nesting_depth,
            pdf_standard,
            title,
            language,
            author,
            description,
            creation_date,
            attachments,
            resources,
            url_fetcher,
        )?;
        let engine = Arc::clone(&self.inner);
        let pdf = py
            .detach(move || engine.render_html_with(html, &opts))
            .map_err(to_py_err)?;
        Ok(PyBytes::new(py, &pdf))
    }

    /// Renders an HTML string and returns `(pdf_bytes, RenderProfile)` with the GIL released.
    #[pyo3(signature = (html, *, base_dir = None, stylesheets = None, max_dom_nodes = None, max_pages = None, max_nesting_depth = None, pdf_standard = None, title = None, language = None, author = None, description = None, creation_date = None, attachments = None, resources = None, url_fetcher = None))]
    #[allow(clippy::too_many_arguments)]
    fn render_profiled<'py>(
        &self,
        py: Python<'py>,
        html: &str,
        base_dir: Option<String>,
        stylesheets: Option<Vec<String>>,
        max_dom_nodes: Option<usize>,
        max_pages: Option<usize>,
        max_nesting_depth: Option<usize>,
        pdf_standard: Option<String>,
        title: Option<String>,
        language: Option<String>,
        author: Option<String>,
        description: Option<String>,
        creation_date: Option<String>,
        attachments: Option<Vec<PyAttachment>>,
        resources: Option<Bound<'py, PyDict>>,
        url_fetcher: Option<Py<PyAny>>,
    ) -> PyResult<(Bound<'py, PyBytes>, PyRenderProfile)> {
        let opts = build_options(
            py,
            self.default_limits,
            base_dir,
            stylesheets,
            max_dom_nodes,
            max_pages,
            max_nesting_depth,
            pdf_standard,
            title,
            language,
            author,
            description,
            creation_date,
            attachments,
            resources,
            url_fetcher,
        )?;
        let engine = Arc::clone(&self.inner);
        let (pdf, profile) = py
            .detach(move || engine.render_html_profiled(html, &opts))
            .map_err(to_py_err)?;
        Ok((PyBytes::new(py, &pdf), PyRenderProfile { inner: profile }))
    }

    /// Lays out and paints an HTML string into a sliceable, mergeable `Document` with the GIL released.
    #[pyo3(signature = (html, *, base_dir = None, stylesheets = None, max_dom_nodes = None, max_pages = None, max_nesting_depth = None, pdf_standard = None, title = None, language = None, author = None, description = None, creation_date = None, attachments = None, resources = None, url_fetcher = None))]
    #[allow(clippy::too_many_arguments)]
    fn render_document(
        &self,
        py: Python<'_>,
        html: &str,
        base_dir: Option<String>,
        stylesheets: Option<Vec<String>>,
        max_dom_nodes: Option<usize>,
        max_pages: Option<usize>,
        max_nesting_depth: Option<usize>,
        pdf_standard: Option<String>,
        title: Option<String>,
        language: Option<String>,
        author: Option<String>,
        description: Option<String>,
        creation_date: Option<String>,
        attachments: Option<Vec<PyAttachment>>,
        resources: Option<Bound<'_, PyDict>>,
        url_fetcher: Option<Py<PyAny>>,
    ) -> PyResult<PyDocument> {
        let opts = build_options(
            py,
            self.default_limits,
            base_dir,
            stylesheets,
            max_dom_nodes,
            max_pages,
            max_nesting_depth,
            pdf_standard,
            title,
            language,
            author,
            description,
            creation_date,
            attachments,
            resources,
            url_fetcher,
        )?;
        let engine = Arc::clone(&self.inner);
        let doc = py
            .detach(move || engine.render_document_with(html, &opts))
            .map_err(to_py_err)?;
        Ok(PyDocument {
            inner: Arc::new(doc),
        })
    }

    /// Renders a batch of HTML strings in parallel across Rayon threads with the GIL released.
    #[pyo3(signature = (htmls, *, base_dir = None, stylesheets = None, max_dom_nodes = None, max_pages = None, max_nesting_depth = None, pdf_standard = None, title = None, language = None, author = None, description = None, creation_date = None, attachments = None, resources = None, url_fetcher = None))]
    #[allow(clippy::too_many_arguments)]
    fn render_batch<'py>(
        &self,
        py: Python<'py>,
        htmls: Vec<String>,
        base_dir: Option<String>,
        stylesheets: Option<Vec<String>>,
        max_dom_nodes: Option<usize>,
        max_pages: Option<usize>,
        max_nesting_depth: Option<usize>,
        pdf_standard: Option<String>,
        title: Option<String>,
        language: Option<String>,
        author: Option<String>,
        description: Option<String>,
        creation_date: Option<String>,
        attachments: Option<Vec<PyAttachment>>,
        resources: Option<Bound<'py, PyDict>>,
        url_fetcher: Option<Py<PyAny>>,
    ) -> PyResult<Vec<Bound<'py, PyBytes>>> {
        let opts = build_options(
            py,
            self.default_limits,
            base_dir,
            stylesheets,
            max_dom_nodes,
            max_pages,
            max_nesting_depth,
            pdf_standard,
            title,
            language,
            author,
            description,
            creation_date,
            attachments,
            resources,
            url_fetcher,
        )?;
        let engine = Arc::clone(&self.inner);
        let results = py.detach(move || engine.render_batch(&htmls, &opts));
        let mut out = Vec::with_capacity(results.len());
        for res in results {
            let pdf = res.map_err(to_py_err)?;
            out.push(PyBytes::new(py, &pdf));
        }
        Ok(out)
    }
}

/// One-shot helper using the shared process-wide Charta engine.
#[pyfunction]
#[pyo3(signature = (html, *, base_dir = None, stylesheets = None, max_dom_nodes = None, max_pages = None, max_nesting_depth = None, pdf_standard = None, title = None, language = None, author = None, description = None, creation_date = None, attachments = None, resources = None, url_fetcher = None))]
#[allow(clippy::too_many_arguments)]
fn render<'py>(
    py: Python<'py>,
    html: &str,
    base_dir: Option<String>,
    stylesheets: Option<Vec<String>>,
    max_dom_nodes: Option<usize>,
    max_pages: Option<usize>,
    max_nesting_depth: Option<usize>,
    pdf_standard: Option<String>,
    title: Option<String>,
    language: Option<String>,
    author: Option<String>,
    description: Option<String>,
    creation_date: Option<String>,
    attachments: Option<Vec<PyAttachment>>,
    resources: Option<Bound<'py, PyDict>>,
    url_fetcher: Option<Py<PyAny>>,
) -> PyResult<Bound<'py, PyBytes>> {
    let opts = build_options(
        py,
        ResourceLimits::default(),
        base_dir,
        stylesheets,
        max_dom_nodes,
        max_pages,
        max_nesting_depth,
        pdf_standard,
        title,
        language,
        author,
        description,
        creation_date,
        attachments,
        resources,
        url_fetcher,
    )?;
    let pdf = py
        .detach(move || default_engine().render_html_with(html, &opts))
        .map_err(to_py_err)?;
    Ok(PyBytes::new(py, &pdf))
}

/// One-shot layout helper returning a sliceable, mergeable `Document`.
#[pyfunction]
#[pyo3(signature = (html, *, base_dir = None, stylesheets = None, max_dom_nodes = None, max_pages = None, max_nesting_depth = None, pdf_standard = None, title = None, language = None, author = None, description = None, creation_date = None, attachments = None, resources = None, url_fetcher = None))]
#[allow(clippy::too_many_arguments)]
fn render_document(
    py: Python<'_>,
    html: &str,
    base_dir: Option<String>,
    stylesheets: Option<Vec<String>>,
    max_dom_nodes: Option<usize>,
    max_pages: Option<usize>,
    max_nesting_depth: Option<usize>,
    pdf_standard: Option<String>,
    title: Option<String>,
    language: Option<String>,
    author: Option<String>,
    description: Option<String>,
    creation_date: Option<String>,
    attachments: Option<Vec<PyAttachment>>,
    resources: Option<Bound<'_, PyDict>>,
    url_fetcher: Option<Py<PyAny>>,
) -> PyResult<PyDocument> {
    let opts = build_options(
        py,
        ResourceLimits::default(),
        base_dir,
        stylesheets,
        max_dom_nodes,
        max_pages,
        max_nesting_depth,
        pdf_standard,
        title,
        language,
        author,
        description,
        creation_date,
        attachments,
        resources,
        url_fetcher,
    )?;
    let doc = py
        .detach(move || default_engine().render_document_with(html, &opts))
        .map_err(to_py_err)?;
    Ok(PyDocument {
        inner: Arc::new(doc),
    })
}

/// One-shot profiled helper using the shared process-wide Charta engine.
#[pyfunction]
#[pyo3(signature = (html, *, base_dir = None, stylesheets = None, max_dom_nodes = None, max_pages = None, max_nesting_depth = None, pdf_standard = None, title = None, language = None, author = None, description = None, creation_date = None, attachments = None, resources = None, url_fetcher = None))]
#[allow(clippy::too_many_arguments)]
fn render_profiled<'py>(
    py: Python<'py>,
    html: &str,
    base_dir: Option<String>,
    stylesheets: Option<Vec<String>>,
    max_dom_nodes: Option<usize>,
    max_pages: Option<usize>,
    max_nesting_depth: Option<usize>,
    pdf_standard: Option<String>,
    title: Option<String>,
    language: Option<String>,
    author: Option<String>,
    description: Option<String>,
    creation_date: Option<String>,
    attachments: Option<Vec<PyAttachment>>,
    resources: Option<Bound<'py, PyDict>>,
    url_fetcher: Option<Py<PyAny>>,
) -> PyResult<(Bound<'py, PyBytes>, PyRenderProfile)> {
    let opts = build_options(
        py,
        ResourceLimits::default(),
        base_dir,
        stylesheets,
        max_dom_nodes,
        max_pages,
        max_nesting_depth,
        pdf_standard,
        title,
        language,
        author,
        description,
        creation_date,
        attachments,
        resources,
        url_fetcher,
    )?;
    let (pdf, profile) = py
        .detach(move || default_engine().render_html_profiled(html, &opts))
        .map_err(to_py_err)?;
    Ok((PyBytes::new(py, &pdf), PyRenderProfile { inner: profile }))
}

/// Parallel batch helper using the shared process-wide Charta engine.
#[pyfunction]
#[pyo3(signature = (htmls, *, base_dir = None, stylesheets = None, max_dom_nodes = None, max_pages = None, max_nesting_depth = None, pdf_standard = None, title = None, language = None, author = None, description = None, creation_date = None, attachments = None, resources = None, url_fetcher = None))]
#[allow(clippy::too_many_arguments)]
fn render_batch<'py>(
    py: Python<'py>,
    htmls: Vec<String>,
    base_dir: Option<String>,
    stylesheets: Option<Vec<String>>,
    max_dom_nodes: Option<usize>,
    max_pages: Option<usize>,
    max_nesting_depth: Option<usize>,
    pdf_standard: Option<String>,
    title: Option<String>,
    language: Option<String>,
    author: Option<String>,
    description: Option<String>,
    creation_date: Option<String>,
    attachments: Option<Vec<PyAttachment>>,
    resources: Option<Bound<'py, PyDict>>,
    url_fetcher: Option<Py<PyAny>>,
) -> PyResult<Vec<Bound<'py, PyBytes>>> {
    let opts = build_options(
        py,
        ResourceLimits::default(),
        base_dir,
        stylesheets,
        max_dom_nodes,
        max_pages,
        max_nesting_depth,
        pdf_standard,
        title,
        language,
        author,
        description,
        creation_date,
        attachments,
        resources,
        url_fetcher,
    )?;
    let results = py.detach(move || default_engine().render_batch(&htmls, &opts));
    let mut out = Vec::with_capacity(results.len());
    for res in results {
        let pdf = res.map_err(to_py_err)?;
        out.push(PyBytes::new(py, &pdf));
    }
    Ok(out)
}

#[pymodule]
fn _charta(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("ChartaError", m.py().get_type::<PyChartaError>())?;
    m.add_class::<PyAttachment>()?;
    m.add_class::<PyBookmark>()?;
    m.add_class::<PyDocument>()?;
    m.add_class::<PyEngine>()?;
    m.add_class::<PyPage>()?;
    m.add_class::<PyRenderProfile>()?;
    m.add_function(wrap_pyfunction!(render, m)?)?;
    m.add_function(wrap_pyfunction!(render_document, m)?)?;
    m.add_function(wrap_pyfunction!(render_profiled, m)?)?;
    m.add_function(wrap_pyfunction!(render_batch, m)?)?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    Ok(())
}
