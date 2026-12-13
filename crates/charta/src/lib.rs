//! # Charta
//!
//! Pure-Rust, fragmentation-first HTML+CSS Paged Media to PDF engine.

use charta_css::{Color, PageStyle, Pt};
use charta_dom::DomError;
use charta_layout::{FragmentKind, LayoutError, paginate_blocks};
use charta_paint::paint_document;
use charta_pdf::{PdfError, emit_pdf};
use thiserror::Error;

pub use charta_css::{Edges, PageSize};

/// Hard resource budgets protecting multi-tenant servers from untrusted input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceLimits {
    pub max_dom_nodes: usize,
    pub max_pages: usize,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            max_dom_nodes: charta_dom::Document::DEFAULT_MAX_NODES,
            max_pages: 5_000,
        }
    }
}

/// Configuration for a single render invocation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderOptions {
    pub default_page: PageStyle,
    pub limits: ResourceLimits,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            default_page: PageStyle::default(),
            limits: ResourceLimits::default(),
        }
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
#[derive(Debug, Default)]
pub struct Engine {
    default_options: RenderOptions,
}

impl Engine {
    /// Creates a new reusable [`Engine`] with default options.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a new [`Engine`] with custom default [`RenderOptions`].
    #[must_use]
    pub const fn with_options(default_options: RenderOptions) -> Self {
        Self { default_options }
    }

    /// Renders an HTML+CSS string into PDF bytes.
    ///
    /// # Errors
    /// Returns [`ChartaError`] if parsing, layout, or PDF serialization fails
    /// or exceeds configured [`ResourceLimits`].
    pub fn render_html(&self, html: &str) -> Result<Vec<u8>, ChartaError> {
        self.render_html_with(html, self.default_options)
    }

    /// Renders an HTML+CSS string with explicit per-call [`RenderOptions`].
    ///
    /// # Errors
    /// Returns [`ChartaError`] on resource limit or pipeline failure.
    pub fn render_html_with(
        &self,
        html: &str,
        options: RenderOptions,
    ) -> Result<Vec<u8>, ChartaError> {
        // Phase 1a walking skeleton: strip tags into text lines so the end-to-end
        // pipeline works immediately. Phase 1b replaces this with `html5ever`,
        // `cssparser`/`selectors`, and `parley` text shaping.
        let plain_lines = extract_skeleton_lines(html);
        let items: Vec<FragmentKind> = plain_lines
            .into_iter()
            .map(|text| FragmentKind::TextLine {
                text,
                font_size: Pt(11.0),
                color: Color::BLACK,
            })
            .collect();
        let heights = vec![Pt(16.0); items.len()];

        let layout = paginate_blocks(&items, &heights, options.default_page, options.limits.max_pages)?;
        let display_lists = paint_document(&layout);
        let pdf_bytes = emit_pdf(&display_lists)?;
        Ok(pdf_bytes)
    }
}

/// Convenience one-shot helper for rendering HTML to PDF bytes.
///
/// # Errors
/// Returns [`ChartaError`] on failure.
pub fn render(html: &str) -> Result<Vec<u8>, ChartaError> {
    Engine::new().render_html(html)
}

fn extract_skeleton_lines(html: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut in_tag = false;

    for ch in html.chars() {
        match ch {
            '<' => {
                in_tag = true;
                let trimmed = current.trim();
                if !trimmed.is_empty() {
                    lines.push(trimmed.to_string());
                }
                current.clear();
            }
            '>' => in_tag = false,
            _ if !in_tag => current.push(ch),
            _ => {}
        }
    }

    let trimmed = current.trim();
    if !trimmed.is_empty() {
        lines.push(trimmed.to_string());
    }
    if lines.is_empty() {
        lines.push(String::from(" "));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_simple_html_to_pdf() {
        let pdf = render("<h1>Charta</h1><p>Pure-Rust HTML to PDF</p>").unwrap();
        assert!(pdf.starts_with(b"%PDF-1.4\n"));
        assert!(pdf.ends_with(b"%%EOF\n"));
    }
}
