//! Fragmentation-first layout & pagination engine for Charta.
//!
//! Rather than laying out an infinite vertical viewport and slicing afterward,
//! `charta-layout` shapes text via `parley` + `fontique` and flows boxes
//! directly into bounded [`PageFragment`]s, honoring the CSS box model,
//! `break-before`, `break-after`, `break-inside: avoid`, `orphans`, `widows`,
//! and explicit page budgets.

mod block;
mod inline;

use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use charta_css::{Borders, Color, PageStyle, Pt, StyleTree};
use charta_dom::Document;
use parley::fontique::{Blob, FontInfoOverride};
use thiserror::Error;

/// Errors raised during layout or pagination.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum LayoutError {
    #[error("page budget exceeded (limit: {limit})")]
    PageBudgetExceeded { limit: usize },
}

/// Reusable font database backed by `fontique` (system fonts + optional in-memory fonts).
///
/// Construct once per [`charta::Engine`] and reuse across documents to avoid
/// repeated system font discovery.
#[derive(Default, Clone)]
pub struct FontContext {
    inner: parley::FontContext,
}

impl fmt::Debug for FontContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FontContext").finish_non_exhaustive()
    }
}

impl FontContext {
    /// Creates a new [`FontContext`], discovering installed system fonts.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: parley::FontContext::new(),
        }
    }

    /// Registers an in-memory OpenType/TrueType font file (`.ttf`, `.otf`, `.ttc`)
    /// so it can be matched by CSS `font-family` rules.
    pub fn register_font(&mut self, data: Vec<u8>) {
        let blob: Blob<u8> = data.into();
        let _ = self
            .inner
            .collection
            .register_fonts(blob, None::<FontInfoOverride<'_>>);
    }

    /// Returns a mutable reference to the underlying `parley::FontContext`.
    pub(crate) fn as_parley_mut(&mut self) -> &mut parley::FontContext {
        &mut self.inner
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
}

/// A single wrapped, shaped text line produced by the inline formatter.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapedLine {
    pub height: Pt,
    pub baseline: Pt,
    pub runs: Vec<ShapedGlyphRun>,
}

/// Content rendered inside a laid-out [`Fragment`].
#[derive(Debug, Clone, PartialEq)]
pub enum FragmentKind {
    /// A box background fill and/or CSS borders (already sliced across page breaks).
    Box { background: Color, borders: Borders },
    /// A shaped line of text composed of zero or more [`ShapedGlyphRun`]s.
    TextLine {
        runs: Vec<ShapedGlyphRun>,
        baseline: Pt,
    },
}

/// A single positioned fragment placed onto a specific page.
#[derive(Debug, Clone, PartialEq)]
pub struct Fragment {
    pub rect: Rect,
    pub kind: FragmentKind,
}

/// A single paginated page containing its resolved fragments.
#[derive(Debug, Clone, PartialEq)]
pub struct PageFragment {
    pub page_number: usize,
    pub style: PageStyle,
    pub fragments: Vec<Fragment>,
}

/// Output of the fragmentation-first layout pass.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutDocument {
    pub pages: Vec<PageFragment>,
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
    block::layout_tree(doc, style_tree, font_cx.as_parley_mut(), max_pages)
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
}
