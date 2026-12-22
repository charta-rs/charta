//! PyO3 native extension module (`charta._charta`) wrapping the pure-Rust Charta engine.
//!
//! All heavy parsing, CSS cascade, Rayon-parallel layout, painting, and PDF serialization
//! run with the Python GIL detached (`py.detach(...)`) inside the `#![forbid(unsafe_code)]`
//! core `charta` crate.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use charta_pdf::{
    AttachmentRelationship, PdfAttachment, PdfDateTime, PdfMetadata, PdfStandard, RenderOptions,
    ResourceLimits,
};
use pyo3::create_exception;
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyBytes;

create_exception!(_charta, PyChartaError, PyRuntimeError);

fn default_engine() -> &'static Arc<charta_pdf::Engine> {
    static ENGINE: OnceLock<Arc<charta_pdf::Engine>> = OnceLock::new();
    ENGINE.get_or_init(|| Arc::new(charta_pdf::Engine::new()))
}

fn to_py_err(err: charta_pdf::ChartaError) -> PyErr {
    PyChartaError::new_err(err.to_string())
}

fn parse_pdf_standard(raw: Option<&str>) -> PyResult<PdfStandard> {
    match raw.map(str::trim) {
        None | Some("") => Ok(PdfStandard::Standard),
        Some(s) if s.eq_ignore_ascii_case("standard") => Ok(PdfStandard::Standard),
        Some(s) if s.eq_ignore_ascii_case("tagged") => Ok(PdfStandard::Tagged),
        Some(s)
            if s.eq_ignore_ascii_case("pdf/ua-1")
                || s.eq_ignore_ascii_case("pdf-ua-1")
                || s.eq_ignore_ascii_case("pdfua1")
                || s.eq_ignore_ascii_case("ua1") =>
        {
            Ok(PdfStandard::PdfUa1)
        }
        Some(s)
            if s.eq_ignore_ascii_case("pdf/a-2b")
                || s.eq_ignore_ascii_case("pdf-a-2b")
                || s.eq_ignore_ascii_case("pdfa2b")
                || s.eq_ignore_ascii_case("a2b") =>
        {
            Ok(PdfStandard::PdfA2b)
        }
        Some(s)
            if s.eq_ignore_ascii_case("pdf/a-3b")
                || s.eq_ignore_ascii_case("pdf-a-3b")
                || s.eq_ignore_ascii_case("pdfa3b")
                || s.eq_ignore_ascii_case("a3b") =>
        {
            Ok(PdfStandard::PdfA3b)
        }
        Some(other) => Err(PyValueError::new_err(format!(
            "unsupported pdf_standard {other:?}; expected 'standard', 'tagged', 'pdf/ua-1', 'pdf/a-2b', or 'pdf/a-3b'"
        ))),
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

#[allow(clippy::too_many_arguments)]
fn build_options(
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
) -> PyResult<RenderOptions> {
    let standard = parse_pdf_standard(pdf_standard.as_deref())?;
    let parsed_date = match creation_date.as_deref() {
        None | Some("") => None,
        Some(raw) => Some(PdfDateTime::parse_iso8601(raw).ok_or_else(|| {
            PyValueError::new_err(format!("invalid ISO 8601 creation_date {raw:?}"))
        })?),
    };
    let mut metadata = PdfMetadata::default();
    metadata.title = title;
    metadata.language = language;
    if let Some(a) = author.filter(|s| !s.is_empty()) {
        metadata.authors.push(a);
    }
    metadata.description = description;
    Ok(RenderOptions {
        limits: ResourceLimits {
            max_dom_nodes: max_dom_nodes.unwrap_or(base_limits.max_dom_nodes),
            max_pages: max_pages.unwrap_or(base_limits.max_pages),
            max_nesting_depth: max_nesting_depth.unwrap_or(base_limits.max_nesting_depth),
        },
        base_dir: base_dir.map(PathBuf::from),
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
    #[pyo3(signature = (html, *, base_dir = None, stylesheets = None, max_dom_nodes = None, max_pages = None, max_nesting_depth = None, pdf_standard = None, title = None, language = None, author = None, description = None, creation_date = None, attachments = None))]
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
    ) -> PyResult<Bound<'py, PyBytes>> {
        let opts = build_options(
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
        )?;
        let engine = Arc::clone(&self.inner);
        let pdf = py
            .detach(move || engine.render_html_with(html, &opts))
            .map_err(to_py_err)?;
        Ok(PyBytes::new(py, &pdf))
    }

    /// Renders an HTML string and returns `(pdf_bytes, RenderProfile)` with the GIL released.
    #[pyo3(signature = (html, *, base_dir = None, stylesheets = None, max_dom_nodes = None, max_pages = None, max_nesting_depth = None, pdf_standard = None, title = None, language = None, author = None, description = None, creation_date = None, attachments = None))]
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
    ) -> PyResult<(Bound<'py, PyBytes>, PyRenderProfile)> {
        let opts = build_options(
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
        )?;
        let engine = Arc::clone(&self.inner);
        let (pdf, profile) = py
            .detach(move || engine.render_html_profiled(html, &opts))
            .map_err(to_py_err)?;
        Ok((PyBytes::new(py, &pdf), PyRenderProfile { inner: profile }))
    }

    /// Renders a batch of HTML strings in parallel across Rayon threads with the GIL released.
    #[pyo3(signature = (htmls, *, base_dir = None, stylesheets = None, max_dom_nodes = None, max_pages = None, max_nesting_depth = None, pdf_standard = None, title = None, language = None, author = None, description = None, creation_date = None, attachments = None))]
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
    ) -> PyResult<Vec<Bound<'py, PyBytes>>> {
        let opts = build_options(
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
#[pyo3(signature = (html, *, base_dir = None, stylesheets = None, max_dom_nodes = None, max_pages = None, max_nesting_depth = None, pdf_standard = None, title = None, language = None, author = None, description = None, creation_date = None, attachments = None))]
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
) -> PyResult<Bound<'py, PyBytes>> {
    let opts = build_options(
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
    )?;
    let pdf = py
        .detach(move || default_engine().render_html_with(html, &opts))
        .map_err(to_py_err)?;
    Ok(PyBytes::new(py, &pdf))
}

/// One-shot profiled helper using the shared process-wide Charta engine.
#[pyfunction]
#[pyo3(signature = (html, *, base_dir = None, stylesheets = None, max_dom_nodes = None, max_pages = None, max_nesting_depth = None, pdf_standard = None, title = None, language = None, author = None, description = None, creation_date = None, attachments = None))]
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
) -> PyResult<(Bound<'py, PyBytes>, PyRenderProfile)> {
    let opts = build_options(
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
    )?;
    let (pdf, profile) = py
        .detach(move || default_engine().render_html_profiled(html, &opts))
        .map_err(to_py_err)?;
    Ok((PyBytes::new(py, &pdf), PyRenderProfile { inner: profile }))
}

/// Parallel batch helper using the shared process-wide Charta engine.
#[pyfunction]
#[pyo3(signature = (htmls, *, base_dir = None, stylesheets = None, max_dom_nodes = None, max_pages = None, max_nesting_depth = None, pdf_standard = None, title = None, language = None, author = None, description = None, creation_date = None, attachments = None))]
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
) -> PyResult<Vec<Bound<'py, PyBytes>>> {
    let opts = build_options(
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
    m.add_class::<PyEngine>()?;
    m.add_class::<PyRenderProfile>()?;
    m.add_function(wrap_pyfunction!(render, m)?)?;
    m.add_function(wrap_pyfunction!(render_profiled, m)?)?;
    m.add_function(wrap_pyfunction!(render_batch, m)?)?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    Ok(())
}
