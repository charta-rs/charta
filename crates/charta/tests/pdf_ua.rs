//! End-to-end PDF/UA-1 (ISO 14289-1), Tagged PDF, and XMP metadata integration tests.

use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use charta_layout::FragmentKind;
use charta_pdf::{
    ArtifactKind, ChartaError, Engine, FragmentTag, PdfMetadata, PdfStandard, RenderOptions,
    StructRole,
};
use charta_pdf_backend::PdfError;

const TINY_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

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
#[allow(clippy::too_many_lines)]
fn renders_full_pdf_ua1_document_with_structure_tree_xmp_lang_tables_lists_links_and_figures() {
    let html = format!(
        r##"<!DOCTYPE html>
<html lang="en-US" dir="ltr">
  <head>
    <meta charset="utf-8" />
    <title>Charta Accessibility Report</title>
    <meta name="author" content="Ada Lovelace" />
    <meta name="description" content="Quarterly accessible PDF report" />
    <meta name="keywords" content="pdf, accessibility, rust" />
    <meta name="generator" content="Charta Test Suite" />
    <style>
      @page {{
        size: A4;
        margin: 20mm;
        @top-left {{ content: "Running Header"; font-size: 8pt; }}
        @bottom-center {{ content: "Page " counter(page) " of " counter(pages); font-size: 8pt; }}
      }}
      body {{ font-size: 11pt; line-height: 1.4; }}
      table {{ width: 100%; border-collapse: collapse; }}
      th, td {{ border: 1pt solid #94a3b8; padding: 4pt; }}
    </style>
  </head>
  <body>
    <article>
      <section>
        <h1>1. Executive Overview</h1>
        <p>
          Welcome to <a href="https://charta.dev">Charta Website</a>.
          Inline French phrase: <span lang="fr">bonjour le monde</span>.
          We generate <abbr title="Portable Document Format">PDF</abbr> files with
          <strong>strong</strong>, <em>emphasized</em>, and <code>inline code</code> text,
          plus an internal <a href="#summary">Summary Table</a> link.
        </p>
        <blockquote>Accessibility is a first-class engineering invariant.</blockquote>

        <h2>1.1 Key Capabilities</h2>
        <ul>
          <li>Logical structure tree</li>
          <li>Artifact-tagged running headers and footers</li>
        </ul>
        <ol type="I">
          <li>Phase One</li>
          <li>Phase Two</li>
        </ol>

        <figure>
          <img src="data:image/png;base64,{TINY_PNG_B64}" width="48" height="48" alt="Company Logo" />
          <img src="data:image/png;base64,{TINY_PNG_B64}" width="16" height="16" alt="" />
          <svg width="120" height="48" viewBox="0 0 120 48" xmlns="http://www.w3.org/2000/svg">
            <title>Revenue Chart</title>
            <rect x="0" y="0" width="120" height="48" fill="#1d4ed8" />
          </svg>
          <figcaption>Figure 1: Brand mark and quarterly revenue visual.</figcaption>
        </figure>
      </section>

      <section id="summary">
        <h2>2. Summary Table</h2>
        <table summary="Quarterly revenue metrics by region">
          <caption>Table 1: Regional Results</caption>
          <thead>
            <tr>
              <th id="col-region" scope="col">Region</th>
              <th id="col-metrics" colspan="2">Metrics</th>
            </tr>
          </thead>
          <tbody>
            <tr>
              <th id="row-na" scope="row">North America</th>
              <td headers="col-region col-metrics">$1.2M</td>
              <td rowspan="2">Verified</td>
            </tr>
            <tr>
              <th scope="row">Europe</th>
              <td headers="col-region">$0.9M</td>
            </tr>
          </tbody>
          <tfoot>
            <tr>
              <th scope="row">Total</th>
              <td colspan="2">$2.1M</td>
            </tr>
          </tfoot>
        </table>
      </section>
    </article>
  </body>
</html>"##
    );

    let engine = Engine::new();
    let opts = RenderOptions {
        pdf_standard: PdfStandard::PdfUa1,
        ..RenderOptions::default()
    };

    let pdf1 = engine.render_html_with(&html, &opts).unwrap();
    let pdf2 = engine.render_html_with(&html, &opts).unwrap();
    assert_valid_pdf(&pdf1, "full PDF/UA-1");
    assert_eq!(
        pdf1, pdf2,
        "PDF/UA-1 output must be byte-for-byte deterministic"
    );

    let lossy = String::from_utf8_lossy(&pdf1);

    // PDF/UA-1 XMP & Catalog compliance markers
    assert!(
        lossy.contains("pdfuaid:part>1</pdfuaid:part"),
        "expected PDF/UA-1 identifier in XMP metadata"
    );
    assert!(
        lossy.contains("/StructTreeRoot"),
        "expected /StructTreeRoot"
    );
    assert!(lossy.contains("/ParentTree"), "expected /ParentTree");
    assert!(lossy.contains("/MarkInfo"), "expected /MarkInfo");
    assert!(lossy.contains("/Marked true"), "expected /Marked true");
    assert!(
        lossy.contains("/Suspects false"),
        "expected /Suspects false"
    );
    assert!(
        lossy.contains("/DisplayDocTitle true"),
        "expected /DisplayDocTitle true"
    );
    assert!(
        lossy.contains("/Tabs /S") || lossy.contains("/Tabs/S"),
        "expected structure tab order /Tabs /S"
    );
    assert!(lossy.contains("/Outlines"), "expected /Outlines");

    // Rich metadata (PDF Info + XMP)
    assert!(lossy.contains("Charta Accessibility Report"));
    assert!(lossy.contains("Ada Lovelace"));
    assert!(lossy.contains("Quarterly accessible PDF report"));
    assert!(lossy.contains("pdf, accessibility, rust"));
    assert!(lossy.contains("Charta Test Suite"));
    assert!(lossy.contains("en-US"));

    // Logical structure roles & accessibility attributes
    assert!(
        lossy.contains("/S /H1") || lossy.contains("/S/H1"),
        "expected H1 structure element"
    );
    assert!(
        lossy.contains("/S /H2") || lossy.contains("/S/H2"),
        "expected H2 structure element"
    );
    assert!(
        lossy.contains("/S /P") || lossy.contains("/S/P"),
        "expected P structure element"
    );
    assert!(lossy.contains("/S /BlockQuote") || lossy.contains("/S/BlockQuote"));
    assert!(lossy.contains("/S /L") || lossy.contains("/S/L"));
    assert!(lossy.contains("/S /LI") || lossy.contains("/S/LI"));
    assert!(lossy.contains("/S /Lbl") || lossy.contains("/S/Lbl"));
    assert!(lossy.contains("/S /LBody") || lossy.contains("/S/LBody"));
    assert!(lossy.contains("/ListNumbering /Disc") || lossy.contains("/ListNumbering/Disc"));
    assert!(
        lossy.contains("/ListNumbering /UpperRoman") || lossy.contains("/ListNumbering/UpperRoman")
    );
    assert!(lossy.contains("/S /Table") || lossy.contains("/S/Table"));
    assert!(lossy.contains("/S /THead") || lossy.contains("/S/THead"));
    assert!(lossy.contains("/S /TBody") || lossy.contains("/S/TBody"));
    assert!(lossy.contains("/S /TFoot") || lossy.contains("/S/TFoot"));
    assert!(lossy.contains("/S /TR") || lossy.contains("/S/TR"));
    assert!(lossy.contains("/S /TH") || lossy.contains("/S/TH"));
    assert!(lossy.contains("/S /TD") || lossy.contains("/S/TD"));
    assert!(lossy.contains("/Scope /Column") || lossy.contains("/Scope/Column"));
    assert!(lossy.contains("/Scope /Row") || lossy.contains("/Scope/Row"));
    assert!(lossy.contains("/ColSpan 2"));
    assert!(lossy.contains("/RowSpan 2"));
    assert!(
        lossy.contains("/Headers"),
        "expected TH/TD /Headers linkage"
    );
    assert!(lossy.contains("/Summary"), "expected table /Summary");
    assert!(lossy.contains("/S /Figure") || lossy.contains("/S/Figure"));
    assert!(lossy.contains("/S /Caption") || lossy.contains("/S/Caption"));
    assert!(lossy.contains("/S /Link") || lossy.contains("/S/Link"));
    assert!(lossy.contains("/OBJR"), "expected tagged annotation /OBJR");
    assert!(lossy.contains("Company Logo"), "expected img alt text");
    assert!(
        lossy.contains("Revenue Chart"),
        "expected SVG <title> alt text"
    );
    assert!(
        lossy.contains("Portable Document Format"),
        "expected <abbr title> expansion"
    );
    assert!(lossy.contains("(fr)"), "expected inline /Lang (fr)");
}

#[test]
fn pdf_ua1_rejects_missing_title_and_missing_figure_alt_text() {
    let engine = Engine::new();
    let ua_opts = RenderOptions {
        pdf_standard: PdfStandard::PdfUa1,
        ..RenderOptions::default()
    };

    // 1. Missing `<title>` fails strict PDF/UA-1 validation.
    let err = engine
        .render_html_with("<p>Untitled document</p>", &ua_opts)
        .unwrap_err();
    match err {
        ChartaError::Pdf(PdfError::Validation(msgs)) => {
            assert!(
                msgs.iter().any(|m| m.contains("title")),
                "expected missing title error, got {msgs:?}"
            );
        }
        other => panic!("expected PdfError::Validation for missing title, got {other:?}"),
    }

    // 2. Supplying explicit metadata title override satisfies PDF/UA-1.
    let override_opts = RenderOptions {
        pdf_standard: PdfStandard::PdfUa1,
        metadata: PdfMetadata {
            title: Some(String::from("Programmatic Title")),
            language: Some(String::from("en")),
            ..PdfMetadata::default()
        },
        ..RenderOptions::default()
    };
    let ok_pdf = engine
        .render_html_with("<p>Now titled</p>", &override_opts)
        .unwrap();
    assert_valid_pdf(&ok_pdf, "override title PDF/UA-1");
    assert!(String::from_utf8_lossy(&ok_pdf).contains("Programmatic Title"));

    // 3. Non-decorative `<img>` missing `alt` fails strict PDF/UA-1 validation.
    let missing_alt_html = format!(
        r#"<html lang="en"><head><title>Image Doc</title></head><body><img src="data:image/png;base64,{TINY_PNG_B64}" width="32" height="32" /></body></html>"#
    );
    let err = engine
        .render_html_with(&missing_alt_html, &ua_opts)
        .unwrap_err();
    match err {
        ChartaError::Pdf(PdfError::Validation(msgs)) => {
            assert!(
                msgs.iter().any(|m| m.contains("alternate text")),
                "expected missing alt text error, got {msgs:?}"
            );
        }
        other => panic!("expected PdfError::Validation for missing alt text, got {other:?}"),
    }

    // 4. Same document succeeds in `PdfStandard::Tagged` mode.
    let tagged_opts = RenderOptions {
        pdf_standard: PdfStandard::Tagged,
        ..RenderOptions::default()
    };
    let tagged_pdf = engine
        .render_html_with(&missing_alt_html, &tagged_opts)
        .unwrap();
    assert_valid_pdf(&tagged_pdf, "tagged mode without alt");
    assert!(String::from_utf8_lossy(&tagged_pdf).contains("/StructTreeRoot"));

    // 5. Explicitly decorative `<img alt="">` and `<svg aria-hidden="true">` pass PDF/UA-1 as Artifacts!
    let decorative_html = format!(
        r##"<html lang="en"><head><title>Decorative Media</title></head><body>
          <p>Content</p>
          <img src="data:image/png;base64,{TINY_PNG_B64}" width="32" height="32" alt="" />
          <svg aria-hidden="true" width="40" height="20" viewBox="0 0 40 20"><rect width="40" height="20" fill="#000"/></svg>
        </body></html>"##
    );
    let dec_pdf = engine.render_html_with(&decorative_html, &ua_opts).unwrap();
    assert_valid_pdf(&dec_pdf, "decorative media PDF/UA-1");
}

#[test]
#[allow(clippy::too_many_lines)]
fn pdf_ua1_multi_page_table_marks_repeated_thead_and_tfoot_as_artifacts() {
    let mut rows = String::new();
    for i in 1..=35 {
        let _ = write!(
            rows,
            "<tr><td>Item #{i}</td><td>Description row {i}</td><td>${}.00</td></tr>",
            i * 10
        );
    }
    let html = format!(
        r#"<!DOCTYPE html>
<html lang="en">
  <head>
    <title>Multi-page Accessible Table</title>
    <style>
      @page {{ size: 400pt 220pt; margin: 20pt; }}
      table {{ width: 100%; border-collapse: collapse; font-size: 10pt; }}
      th, td {{ border: 0.5pt solid #cbd5e1; padding: 3pt; }}
    </style>
  </head>
  <body>
    <table>
      <thead><tr><th>Code</th><th>Description</th><th>Amount</th></tr></thead>
      <tbody>{rows}</tbody>
      <tfoot><tr><th scope="row">Total</th><td colspan="2">$6,300.00</td></tr></tfoot>
    </table>
  </body>
</html>"#
    );

    let engine = Engine::new();
    let opts = RenderOptions {
        pdf_standard: PdfStandard::PdfUa1,
        ..RenderOptions::default()
    };

    let layout = engine.layout_html_with(&html, &opts).unwrap();
    assert!(
        layout.pages.len() >= 3,
        "expected >= 3 pages, got {}",
        layout.pages.len()
    );

    // StructTree has exactly 1 THead and 1 TFoot.
    let thead_count = layout
        .struct_tree
        .nodes
        .iter()
        .filter(|n| matches!(n.role, StructRole::THead))
        .count();
    let tfoot_count = layout
        .struct_tree
        .nodes
        .iter()
        .filter(|n| matches!(n.role, StructRole::TFoot))
        .count();
    assert_eq!(thead_count, 1);
    assert_eq!(tfoot_count, 1);

    // On page 1, `Code` header is real Struct content; `Total` repeated footer is Artifact(Footer).
    let p1_code_tag = layout.pages[0]
        .fragments
        .iter()
        .find_map(|f| match &f.kind {
            FragmentKind::TextLine { runs, .. } if runs.iter().any(|r| r.text.contains("Code")) => {
                Some(f.tag)
            }
            _ => None,
        })
        .expect("Code header on page 1");
    assert!(matches!(p1_code_tag, FragmentTag::Struct(_)));

    let p1_total_tag = layout.pages[0]
        .fragments
        .iter()
        .find_map(|f| match &f.kind {
            FragmentKind::TextLine { runs, .. }
                if runs.iter().any(|r| r.text.contains("Total")) =>
            {
                Some(f.tag)
            }
            _ => None,
        })
        .expect("Total footer on page 1");
    assert_eq!(p1_total_tag, FragmentTag::Artifact(ArtifactKind::Footer));

    // On page 2, repeated `Code` header is Artifact(Header).
    let p2_code_tag = layout.pages[1]
        .fragments
        .iter()
        .find_map(|f| match &f.kind {
            FragmentKind::TextLine { runs, .. } if runs.iter().any(|r| r.text.contains("Code")) => {
                Some(f.tag)
            }
            _ => None,
        })
        .expect("repeated Code header on page 2");
    assert_eq!(p2_code_tag, FragmentTag::Artifact(ArtifactKind::Header));

    // On final page, `Total` footer is real Struct content!
    let last_page = layout.pages.last().unwrap();
    let last_total_tag = last_page
        .fragments
        .iter()
        .find_map(|f| match &f.kind {
            FragmentKind::TextLine { runs, .. }
                if runs.iter().any(|r| r.text.contains("Total")) =>
            {
                Some(f.tag)
            }
            _ => None,
        })
        .expect("Total footer on last page");
    assert!(matches!(last_total_tag, FragmentTag::Struct(_)));

    // End-to-end strict PDF/UA-1 serialization must pass!
    let pdf = engine.render_html_with(&html, &opts).unwrap();
    assert_valid_pdf(&pdf, "multi-page table PDF/UA-1");
}

#[test]
fn pdf_ua1_handles_duplicate_ids_dangling_headers_and_no_headings() {
    let html = r##"<!DOCTYPE html>
<html lang="en">
  <head><title>Edge Cases</title></head>
  <body>
    <div style="display: none"><p id="hidden-id">Hidden</p></div>
    <div></div>
    <p>Paragraph with <a href="#missing-anchor">broken internal link</a> and <a href="https://example.com">valid link</a>.</p>
    <table>
      <tr><th id="dup">Col A</th><th id="dup">Col B</th></tr>
      <tr><td headers="dup nonexistent hidden-id">Value 1</td><td>Value 2</td></tr>
    </table>
  </body>
</html>"##;

    let engine = Engine::new();
    let opts = RenderOptions {
        pdf_standard: PdfStandard::PdfUa1,
        ..RenderOptions::default()
    };
    let pdf = engine.render_html_with(html, &opts).unwrap();
    assert_valid_pdf(&pdf, "edge cases PDF/UA-1");
    assert!(String::from_utf8_lossy(&pdf).contains("pdfuaid:part>1</pdfuaid:part"));
}

#[test]
fn renders_benchmark_corpus_in_pdf_ua1_and_tagged_modes() {
    let corpus_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../benchmarks/corpus");
    if !corpus_dir.exists() {
        return;
    }

    let engine = Engine::new();
    let ua_opts = RenderOptions {
        pdf_standard: PdfStandard::PdfUa1,
        ..RenderOptions::default()
    };
    let tagged_opts = RenderOptions {
        pdf_standard: PdfStandard::Tagged,
        ..RenderOptions::default()
    };

    // All 5 benchmark corpus documents pass strict PDF/UA-1 validation!
    for file in [
        "01_invoice.html",
        "02_financial_report.html",
        "03_resume_flex.html",
        "04_contract_paged.html",
        "05_styled_svg_report.html",
    ] {
        let path = corpus_dir.join(file);
        if path.exists() {
            let html = fs::read_to_string(&path).unwrap();
            let pdf1 = engine.render_html_with(&html, &ua_opts).unwrap();
            assert_valid_pdf(&pdf1, file);
            let lossy = String::from_utf8_lossy(&pdf1);
            assert!(
                lossy.contains("pdfuaid:part>1</pdfuaid:part"),
                "{file} missing PDF/UA-1 XMP marker"
            );
            assert!(
                lossy.contains("/StructTreeRoot"),
                "{file} missing /StructTreeRoot"
            );
            if file == "01_invoice.html" {
                let pdf2 = engine.render_html_with(&html, &ua_opts).unwrap();
                assert_eq!(pdf1, pdf2, "{file} PDF/UA-1 must be deterministic");
            }
        }
    }

    // Verify Tagged mode also succeeds on the SVG report.
    let svg_path = corpus_dir.join("05_styled_svg_report.html");
    if svg_path.exists() {
        let html = fs::read_to_string(&svg_path).unwrap();
        let tagged_pdf = engine.render_html_with(&html, &tagged_opts).unwrap();
        assert_valid_pdf(&tagged_pdf, "05_styled_svg_report.html tagged");
        assert!(String::from_utf8_lossy(&tagged_pdf).contains("/StructTreeRoot"));
    }
}
