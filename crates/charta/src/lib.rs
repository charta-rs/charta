//! # Charta
//!
//! Pure-Rust, fragmentation-first HTML+CSS Paged Media to PDF engine.

use charta_css::parser::parse_stylesheet_into;
use charta_css::{Color, Display, PageStyle, Pt, StyleTree, Stylesheet, resolve_styles};
use charta_dom::{Document, DomError, NodeData};
use charta_layout::{FragmentKind, LayoutError, paginate_blocks};
use charta_paint::paint_document;
use charta_pdf::{PdfError, emit_pdf};
use thiserror::Error;

pub use charta_css::{ComputedStyle, Edges, PageSize};
pub use charta_dom::Document as DomDocument;

/// Hard resource budgets protecting multi-tenant servers from untrusted input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceLimits {
    pub max_dom_nodes: usize,
    pub max_pages: usize,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            max_dom_nodes: Document::DEFAULT_MAX_NODES,
            max_pages: 5_000,
        }
    }
}

/// Configuration for a single render invocation.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RenderOptions {
    pub default_page: PageStyle,
    pub limits: ResourceLimits,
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

    /// Parses an HTML document and resolves all `<style>` rules, inline styles, and `@page` rules.
    ///
    /// # Errors
    /// Returns [`ChartaError::Dom`] if parsing exceeds `options.limits.max_dom_nodes`.
    pub fn parse_and_style(
        &self,
        html: &str,
        options: RenderOptions,
    ) -> Result<(Document, StyleTree), ChartaError> {
        let doc = Document::parse_html_with_max_nodes(html, options.limits.max_dom_nodes)?;
        let mut stylesheet = Stylesheet::default();
        for css in doc.style_sheets() {
            parse_stylesheet_into(&css, &mut stylesheet);
        }
        let style_tree = resolve_styles(&doc, &stylesheet, options.default_page);
        Ok((doc, style_tree))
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
        let (doc, style_tree) = self.parse_and_style(html, options)?;
        let (items, heights) = collect_styled_lines(&doc, &style_tree);

        let layout = paginate_blocks(&items, &heights, style_tree.page, options.limits.max_pages)?;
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

/// Walks visible DOM nodes (skipping `display: none` subtrees) and extracts styled
/// text lines for the Milestone 1 vertical-block layout bridge.
fn collect_styled_lines(doc: &Document, style_tree: &StyleTree) -> (Vec<FragmentKind>, Vec<Pt>) {
    let mut items = Vec::new();
    let mut heights = Vec::new();
    let start = doc.body().unwrap_or_else(|| doc.root());

    // Iterative explicit stack traversal to skip `display: none` subtrees without recursion.
    let mut stack = vec![start];
    while let Some(node_id) = stack.pop() {
        let style = style_tree.get(node_id);
        match &doc.get(node_id).data {
            NodeData::Element(_) => {
                if style.display == Display::None {
                    continue;
                }
                let mut child = doc.get(node_id).last_child;
                while let Some(child_id) = child {
                    stack.push(child_id);
                    child = doc.get(child_id).prev_sibling;
                }
            }
            NodeData::Text(raw) => {
                let normalized = collapse_whitespace(raw);
                if !normalized.is_empty() {
                    let font_size = style.font_size;
                    let line_height = Pt((font_size.raw() * style.line_height).max(font_size.raw() + 2.0));
                    items.push(FragmentKind::TextLine {
                        text: normalized,
                        font_size,
                        color: style.color,
                    });
                    heights.push(line_height);
                }
            }
            NodeData::Document | NodeData::DocumentFragment => {
                let mut child = doc.get(node_id).last_child;
                while let Some(child_id) = child {
                    stack.push(child_id);
                    child = doc.get(child_id).prev_sibling;
                }
            }
            NodeData::Doctype { .. }
            | NodeData::Comment(_)
            | NodeData::ProcessingInstruction { .. } => {}
        }
    }

    if items.is_empty() {
        items.push(FragmentKind::TextLine {
            text: String::from(" "),
            font_size: Pt(12.0),
            color: Color::BLACK,
        });
        heights.push(Pt(16.0));
    }

    (items, heights)
}

fn collapse_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = false;
    for ch in input.chars() {
        if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    #[test]
    fn renders_simple_html_to_pdf() {
        let pdf = render("<h1>Charta</h1><p>Pure-Rust HTML to PDF</p>").unwrap();
        assert!(pdf.starts_with(b"%PDF-1.4\n"));
        assert!(pdf.ends_with(b"%%EOF\n"));
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("(Charta)"));
        assert!(text.contains("(Pure-Rust HTML to PDF)"));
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

        let pdf = render(html).unwrap();
        let text = String::from_utf8_lossy(&pdf);
        // US Letter landscape is 792.00 x 612.00 pt
        assert!(text.contains("/MediaBox [0 0 792.00 612.00]"));
        assert!(text.contains("(Visible Heading)"));
        // Red color (1.000 0.000 0.000 rg) and 20.00 Tf from CSS
        assert!(text.contains("1.000 0.000 0.000 rg /F1 20.00 Tf"));
        assert!(!text.contains("Hidden Title"));
        assert!(!text.contains("Should Not Appear"));
        assert!(!text.contains("@page"));
    }

    #[test]
    fn enforces_dom_node_budget_end_to_end() {
        let engine = Engine::new();
        let opts = RenderOptions {
            limits: ResourceLimits {
                max_dom_nodes: 4,
                max_pages: 10,
            },
            ..RenderOptions::default()
        };
        let err = engine
            .render_html_with("<div><p>a</p><p>b</p><p>c</p></div>", opts)
            .unwrap_err();
        assert!(matches!(
            err,
            ChartaError::Dom(DomError::NodeBudgetExceeded { limit: 4 })
        ));
    }

    #[test]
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
            assert!(
                pdf.starts_with(b"%PDF-1.4\n"),
                "invalid PDF header for {}",
                path.display()
            );
            assert!(
                pdf.ends_with(b"%%EOF\n"),
                "invalid PDF EOF for {}",
                path.display()
            );
        }
    }
}
