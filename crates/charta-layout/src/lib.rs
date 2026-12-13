//! Fragmentation-first layout & pagination engine for Charta.
//!
//! Rather than laying out an infinite vertical viewport and slicing afterward,
//! `charta-layout` shapes text via `parley` + `fontique` and flows boxes
//! directly into bounded [`PageFragment`]s, honoring the CSS box model,
//! `break-before`, `break-after`, `break-inside: avoid`, `orphans`, `widows`,
//! and explicit page budgets.

mod block;
mod inline;
mod media;
mod table;
mod taffy_layout;

use std::fmt;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use charta_css::{Borders, Color, CornerRadii, PageStyle, Pt, StyleTree};
use charta_dom::Document;
use parley::fontique::{Blob, FontInfoOverride};
use thiserror::Error;

pub use media::ImageSource;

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
    Box {
        background: Color,
        borders: Borders,
        border_radius: CornerRadii,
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
    block::layout_tree(doc, style_tree, font_cx.as_parley_mut(), max_pages, base_dir)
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
        assert!((c1.width.raw() - 100.0).abs() < 1.0, "col1 width={}", c1.width.raw());
        assert!((c2.width.raw() - 300.0).abs() < 1.0, "col2 width={}", c2.width.raw());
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
        assert!(saw_red_4pt_vertical, "expected 4pt red collapsed border to win");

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
        assert!(p2.contains("CLUSTER") && p2.contains("C1") && p2.contains("C2") && p2.contains("C3"));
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
        assert!(caption.y.raw() < outer.y.raw(), "top caption must appear above rows");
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
        assert_eq!(images.len(), 2, "expected 1 PNG img + 1 inline SVG fragment");

        // 1x1 PNG inside 80x40 box with `object-fit: contain` centers as a 40x40 square!
        assert!(matches!(images[0].kind, FragmentKind::Image { source: ImageSource::Png(_), .. }));
        assert!((images[0].rect.width.raw() - 40.0).abs() < 0.5);
        assert!((images[0].rect.height.raw() - 40.0).abs() < 0.5);

        // 200x100 px SVG -> 150pt x 75pt!
        assert!(matches!(images[1].kind, FragmentKind::Image { source: ImageSource::Svg(_), .. }));
        assert!((images[1].rect.width.raw() - 150.0).abs() < 0.5);
        assert!((images[1].rect.height.raw() - 75.0).abs() < 0.5);
    }
}
