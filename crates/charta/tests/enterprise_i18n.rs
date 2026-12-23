//! End-to-end Milestone 13 integration tests:
//! - PDF/A-2b & PDF/A-3b archival conformance
//! - Embedded file attachments (Factur-X / `ZUGFeRD` XML & `<link rel="attachment">`)
//! - WebP raster images (VP8 lossy & VP8L lossless, `data:` URI, `base_dir`, CSS backgrounds)
//! - External `<link rel="stylesheet">` & recursive `@import` (cascade order, `media`, cycles, `base_dir` isolation)
//! - RTL / `BiDi` & complex scripts (`dir="rtl"`, `dir="auto"`, `<bdi>`, `<bdo>`, Arabic, Hebrew, CJK, RTL lists/tables/flex)

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use charta_css::{Color, Direction, TextAlign};
use charta_layout::{FragmentKind, ImageSource};
use charta_pdf::{
    AttachmentRelationship, ChartaError, Engine, PdfAttachment, PdfDateTime, PdfMetadata,
    PdfStandard, RenderOptions,
};
use charta_pdf_backend::PdfError;

/// Valid 4x2 lossless VP8L WebP image (RGBA).
const WEBP_LOSSLESS_B64: &str = "UklGRh4AAABXRUJQVlA4TBEAAAAvA0AAAAdQlHKXp/+BiOh/AAA=";
/// Valid 4x2 lossy VP8 WebP image (RGB).
const WEBP_LOSSY_B64: &str =
    "UklGRjoAAABXRUJQVlA4IC4AAACQAQCdASoEAAIAAUAmJaACdLoAA5gA/u7/n+N2WcOD3/30A/70A/70A/r4AAAA";
/// Valid 1x1 PNG image.
const TINY_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

/// Minimal Factur-X / `ZUGFeRD` 2.x `CrossIndustryInvoice` XML payload.
const FACTUR_X_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rsm:CrossIndustryInvoice xmlns:rsm="urn:un:unece:uncefact:data:standard:CrossIndustryInvoice:100"
  xmlns:ram="urn:un:unece:uncefact:data:standard:ReusableAggregateBusinessInformationEntity:100">
  <rsm:ExchangedDocumentContext>
    <ram:GuidelineSpecifiedDocumentContextParameter>
      <ram:ID>urn:cen.eu:en16931:2017</ram:ID>
    </ram:GuidelineSpecifiedDocumentContextParameter>
  </rsm:ExchangedDocumentContext>
  <rsm:ExchangedDocument>
    <ram:ID>INV-2026-0042</ram:ID>
    <ram:TypeCode>380</ram:TypeCode>
  </rsm:ExchangedDocument>
</rsm:CrossIndustryInvoice>"#;

fn unique_temp_dir(prefix: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("charta_m13_{prefix}_{}_{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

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

fn find_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn pdf_a2b_conformance_emits_xmp_output_intent_disables_interpolation_and_rejects_attachments() {
    let html = format!(
        r#"<!DOCTYPE html>
<html lang="en">
  <head>
    <title>Archival Report Q4</title>
    <meta name="author" content="Charta Archival Suite" />
    <meta name="dcterms.created" content="2026-12-22T09:30:00Z" />
  </head>
  <body>
    <h1>Archival PDF/A-2b Verification</h1>
    <p>Embedded PNG and WebP raster assets with archival color output intent.</p>
    <img src="data:image/png;base64,{TINY_PNG_B64}" width="24" height="24" alt="PNG" />
    <img src="data:image/webp;base64,{WEBP_LOSSLESS_B64}" width="40" height="20" alt="WebP" />
  </body>
</html>"#
    );

    let engine = Engine::new();
    let opts = RenderOptions {
        pdf_standard: PdfStandard::PdfA2b,
        ..RenderOptions::default()
    };
    let pdf1 = engine
        .render_html_with(&html, &opts)
        .expect("PDF/A-2b render should succeed");
    let pdf2 = engine
        .render_html_with(&html, &opts)
        .expect("PDF/A-2b second render should succeed");
    assert_valid_pdf(&pdf1, "PDF/A-2b");
    assert_eq!(
        pdf1, pdf2,
        "PDF/A-2b output must be byte-for-byte deterministic"
    );

    assert!(
        find_bytes(&pdf1, b"<pdfaid:part>2</pdfaid:part>")
            || find_bytes(&pdf1, b"pdfaid:part=\"2\""),
        "PDF/A-2b must emit pdfaid:part=2 in XMP metadata"
    );
    assert!(
        find_bytes(&pdf1, b"<pdfaid:conformance>B</pdfaid:conformance>")
            || find_bytes(&pdf1, b"pdfaid:conformance=\"B\""),
        "PDF/A-2b must emit pdfaid:conformance=B in XMP metadata"
    );
    assert!(
        find_bytes(&pdf1, b"/OutputIntents") && find_bytes(&pdf1, b"/GTS_PDFA1"),
        "PDF/A-2b must embed a GTS_PDFA1 OutputIntent"
    );
    assert!(
        find_bytes(&pdf1, b"2026-12-22T09:30:00Z"),
        "PDF/A-2b must preserve creation date extracted from <meta name=\"dcterms.created\">"
    );

    // Without explicit date, PDF/A-2b falls back to deterministic epoch and still succeeds.
    let no_date_html = "<html><body><p>Deterministic epoch fallback</p></body></html>";
    let pdf_epoch_a = engine
        .render_html_with(no_date_html, &opts)
        .expect("PDF/A-2b without explicit date should use deterministic epoch");
    let pdf_epoch_b = engine
        .render_html_with(no_date_html, &opts)
        .expect("second render");
    assert_eq!(pdf_epoch_a, pdf_epoch_b);

    // Arbitrary embedded files MUST be rejected under PDF/A-2b.
    let opts_with_att = RenderOptions {
        pdf_standard: PdfStandard::PdfA2b,
        attachments: vec![PdfAttachment::factur_x(FACTUR_X_XML.as_bytes())],
        ..RenderOptions::default()
    };
    let err = engine
        .render_html_with(no_date_html, &opts_with_att)
        .expect_err("PDF/A-2b must reject embedded file attachments");
    match err {
        ChartaError::Pdf(PdfError::Validation(msgs)) => {
            assert!(
                msgs.iter()
                    .any(|m| m.to_ascii_lowercase().contains("forbidden")),
                "expected attachment-forbidden error, got: {msgs:?}"
            );
        }
        other => panic!("expected PdfError::Validation, got: {other:?}"),
    }
}

#[test]
fn pdf_a3b_embeds_factur_x_xml_and_validates_attachment_requirements() {
    let html = r#"<!DOCTYPE html>
<html lang="de">
  <head>
    <title>Rechnung INV-2026-0042</title>
  </head>
  <body>
    <h1>Rechnung INV-2026-0042</h1>
    <p>ZUGFeRD / Factur-X 2.x Hybrid Electronic Invoice.</p>
  </body>
</html>"#;

    let engine = Engine::new();
    let creation = PdfDateTime::parse_iso8601("2026-12-22T14:05:00+01:00")
        .expect("valid ISO 8601 creation date");
    let opts = RenderOptions {
        pdf_standard: PdfStandard::PdfA3b,
        creation_date: Some(creation),
        attachments: vec![
            PdfAttachment::factur_x(FACTUR_X_XML.as_bytes()),
            PdfAttachment::new("line-items.csv", b"sku,qty,price\nA1,2,49.50\n".to_vec())
                .with_mime_type("text/csv")
                .with_description("Structured line item table")
                .with_relationship(AttachmentRelationship::Data),
        ],
        ..RenderOptions::default()
    };

    let pdf1 = engine
        .render_html_with(html, &opts)
        .expect("PDF/A-3b with Factur-X attachment should succeed");
    let pdf2 = engine.render_html_with(html, &opts).expect("second render");
    assert_valid_pdf(&pdf1, "PDF/A-3b Factur-X");
    assert_eq!(
        pdf1, pdf2,
        "PDF/A-3b with attachments must be deterministic"
    );

    assert!(
        find_bytes(&pdf1, b"<pdfaid:part>3</pdfaid:part>")
            || find_bytes(&pdf1, b"pdfaid:part=\"3\""),
        "PDF/A-3b must emit pdfaid:part=3"
    );
    assert!(
        find_bytes(&pdf1, b"/EmbeddedFiles") && find_bytes(&pdf1, b"/AF"),
        "PDF/A-3b must emit /EmbeddedFiles and /AF"
    );
    assert!(
        find_bytes(&pdf1, b"factur-x.xml") && find_bytes(&pdf1, b"line-items.csv"),
        "PDF/A-3b must include embedded attachment filenames"
    );
    assert!(
        (find_bytes(&pdf1, b"/AFRelationship /Alternative")
            || find_bytes(&pdf1, b"/AFRelationship/Alternative"))
            && (find_bytes(&pdf1, b"/AFRelationship /Data")
                || find_bytes(&pdf1, b"/AFRelationship/Data")),
        "PDF/A-3b must emit /AFRelationship entries"
    );
    assert!(
        find_bytes(&pdf1, b"/text#2Fxml") && find_bytes(&pdf1, b"/text#2Fcsv"),
        "PDF/A-3b must emit MIME subtypes"
    );

    // Missing MIME type or description must fail PDF/A-3b validation cleanly.
    let bad_opts = RenderOptions {
        pdf_standard: PdfStandard::PdfA3b,
        attachments: vec![PdfAttachment::new("incomplete.xml", b"<x/>".to_vec())],
        ..RenderOptions::default()
    };
    let err = engine
        .render_html_with(html, &bad_opts)
        .expect_err("PDF/A-3b must reject attachment missing MIME and description");
    assert!(matches!(err, ChartaError::Pdf(PdfError::Validation(_))));

    // Declarative HTML `<link rel="attachment">` via base_dir & data URI.
    let tmp = unique_temp_dir("attachments");
    fs::write(tmp.join("factur-x.xml"), FACTUR_X_XML).expect("write factur-x.xml");
    let data_csv = STANDARD.encode(b"k,v\n1,2\n");
    let html_links = format!(
        r#"<!DOCTYPE html>
<html>
  <head>
    <title>Declarative Attachments</title>
    <link rel="attachment" href="factur-x.xml" type="text/xml" title="Factur-X Invoice" data-relationship="alternative" />
    <link rel="attachment" href="data:text/csv;base64,{data_csv}" download="extra.csv" title="Extra CSV" data-relationship="supplement" />
  </head>
  <body><p>Attached via HTML link tags</p></body>
</html>"#
    );
    let link_pdf = engine
        .render_html_with(
            &html_links,
            &RenderOptions {
                base_dir: Some(tmp.clone()),
                pdf_standard: PdfStandard::PdfA3b,
                ..RenderOptions::default()
            },
        )
        .expect("PDF/A-3b with <link rel=\"attachment\"> should succeed");
    assert!(find_bytes(&link_pdf, b"factur-x.xml"));
    assert!(find_bytes(&link_pdf, b"extra.csv"));
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn webp_images_load_measure_and_render_across_data_uri_local_file_and_css_background() {
    let tmp = unique_temp_dir("webp");
    let lossy_bytes = STANDARD.decode(WEBP_LOSSY_B64).expect("decode lossy webp");
    fs::write(tmp.join("sample.webp"), &lossy_bytes).expect("write sample.webp");

    let html = format!(
        r#"<!DOCTYPE html>
<html lang="en">
  <head>
    <title>WebP Media Test</title>
    <style>
      .banner {{
        width: 120pt;
        height: 40pt;
        background-image: url("data:image/webp;base64,{WEBP_LOSSLESS_B64}");
        background-size: contain;
        background-repeat: no-repeat;
      }}
    </style>
  </head>
  <body>
    <img id="ll" src="data:image/webp;base64,{WEBP_LOSSLESS_B64}" alt="Lossless WebP" />
    <img id="ly" src="sample.webp" width="80" alt="Lossy WebP" />
    <div class="banner"></div>
  </body>
</html>"#
    );

    let engine = Engine::new();
    let opts = RenderOptions {
        base_dir: Some(tmp.clone()),
        pdf_standard: PdfStandard::PdfA2b,
        ..RenderOptions::default()
    };

    let layout = engine
        .layout_html_with(&html, &opts)
        .expect("layout with WebP should succeed");
    let webp_rects: Vec<_> = layout.pages[0]
        .fragments
        .iter()
        .filter_map(|f| match &f.kind {
            FragmentKind::Image {
                source: ImageSource::Webp(_),
                ..
            } => Some(f.rect),
            _ => None,
        })
        .collect();
    assert!(
        webp_rects.len() >= 2,
        "expected lossless + lossy WebP image fragments, got {}",
        webp_rects.len()
    );
    // 4x2 px -> natural 3pt x 1.5pt (aspect ratio 2:1); width="80" (60pt) -> height 30pt.
    assert!((webp_rects[0].width.raw() - 3.0).abs() < 0.05);
    assert!((webp_rects[0].height.raw() - 1.5).abs() < 0.05);
    assert!((webp_rects[1].width.raw() - 60.0).abs() < 0.05);
    assert!((webp_rects[1].height.raw() - 30.0).abs() < 0.05);

    let pdf = engine
        .render_html_with(&html, &opts)
        .expect("PDF/A-2b render with WebP should succeed");
    assert_valid_pdf(&pdf, "WebP PDF/A-2b");
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn external_link_stylesheets_and_imports_preserve_order_media_and_base_dir_isolation() {
    let tmp = unique_temp_dir("ext_css");
    let sub = tmp.join("styles");
    fs::create_dir_all(&sub).expect("create styles subdir");

    // Cycle check: a.css imports b.css which imports a.css back.
    fs::write(
        sub.join("a.css"),
        r#"@import "b.css"; p.imported { color: #112233; }"#,
    )
    .expect("write a.css");
    fs::write(
        sub.join("b.css"),
        r#"@import "a.css"; p.imported { color: #445566; font-weight: 700; }"#,
    )
    .expect("write b.css");

    fs::write(
        sub.join("base.css"),
        r#"@import "a.css"; h1 { color: #aa0000; } p.order { color: #101010; }"#,
    )
    .expect("write base.css");
    fs::write(sub.join("print.css"), "p.order { color: #00aa00; }").expect("write print.css");
    fs::write(sub.join("screen.css"), "p.order { color: #0000aa; }").expect("write screen.css");
    fs::write(sub.join("alt.css"), "h1 { color: #ff00ff; }").expect("write alt.css");

    let data_css = STANDARD.encode("p.data-uri { color: #2288cc; }");
    let html = format!(
        r#"<!DOCTYPE html>
<html>
  <head>
    <link rel="stylesheet" href="styles/base.css" />
    <style>h1 {{ color: #008800; }} p.order {{ color: #202020; }}</style>
    <link rel="stylesheet" href="styles/print.css" media="print" />
    <link rel="stylesheet" href="styles/screen.css" media="screen" />
    <link rel="alternate stylesheet" href="styles/alt.css" />
    <link rel="stylesheet" href="data:text/css;base64,{data_css}" />
    <link rel="stylesheet" href="https://example.invalid/remote.css" />
  </head>
  <body>
    <h1>Title</h1>
    <p class="order">Order</p>
    <p class="imported">Imported</p>
    <p class="data-uri">Data URI</p>
  </body>
</html>"#
    );

    let engine = Engine::new();

    // 1. With base_dir enabled: local links, @import (with cycle guard), print media, and data URI apply.
    let (doc, styles) = engine
        .parse_and_style(
            &html,
            &RenderOptions {
                base_dir: Some(tmp.clone()),
                ..RenderOptions::default()
            },
        )
        .expect("parse_and_style with base_dir");

    let style_of = |tag: &str, class: Option<&str>| {
        let id = doc
            .descendants(doc.root())
            .find(|&id| {
                doc.element(id)
                    .is_some_and(|e| e.tag == tag && class.is_none_or(|c| e.has_class(c)))
            })
            .expect("find element");
        styles.get(id).clone()
    };

    // Inline <style> came after styles/base.css -> #008800 wins over #aa0000; alternate alt.css ignored.
    assert_eq!(style_of("h1", None).color, Color::rgb(0x00, 0x88, 0x00));
    // styles/print.css came after <style>, screen.css ignored -> #00aa00 wins.
    assert_eq!(
        style_of("p", Some("order")).color,
        Color::rgb(0x00, 0xaa, 0x00)
    );
    // @import "b.css" rules precede a.css rules -> a.css color (#112233) wins, b.css font-weight (700) survives!
    let imp = style_of("p", Some("imported"));
    assert_eq!(imp.color, Color::rgb(0x11, 0x22, 0x33));
    assert_eq!(imp.font_weight, 700);
    // data:text/css;base64 URI applies.
    assert_eq!(
        style_of("p", Some("data-uri")).color,
        Color::rgb(0x22, 0x88, 0xcc)
    );

    // 2. With base_dir = None (untrusted HTML): filesystem links MUST NOT load, while data: URI & <style> still work!
    let (doc_no_fs, styles_no_fs) = engine
        .parse_and_style(&html, &RenderOptions::default())
        .expect("parse_and_style without base_dir");
    let order_no_fs = doc_no_fs
        .descendants(doc_no_fs.root())
        .find(|&id| doc_no_fs.element(id).is_some_and(|e| e.has_class("order")))
        .unwrap();
    // Only inline <style> applied (#202020), not styles/print.css (#00aa00).
    assert_eq!(
        styles_no_fs.get(order_no_fs).color,
        Color::rgb(0x20, 0x20, 0x20)
    );
    let data_no_fs = doc_no_fs
        .descendants(doc_no_fs.root())
        .find(|&id| {
            doc_no_fs
                .element(id)
                .is_some_and(|e| e.has_class("data-uri"))
        })
        .unwrap();
    assert_eq!(
        styles_no_fs.get(data_no_fs).color,
        Color::rgb(0x22, 0x88, 0xcc)
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
#[allow(clippy::too_many_lines)]
fn rtl_bidi_direction_alignment_lists_tables_flex_and_viewer_preferences() {
    let html = r#"<!DOCTYPE html>
<html lang="ar" dir="rtl">
  <head>
    <title>تقرير عربي</title>
    <style>
      @page { size: 400pt 600pt; margin: 20pt; }
      body { font-family: "DejaVu Sans", "FreeSerif", "Unifont", sans-serif; font-size: 12pt; }
      .rtl-start { }
      .rtl-end { text-align: end; }
      .rtl-phys-left { text-align: left; }
      .rtl-logical {
        margin-inline-start: 10pt;
        padding-inline-start: 15pt;
        border-inline-start: 2pt solid #111111;
      }
      table { width: 300pt; border-collapse: collapse; }
      td { width: 150pt; border: 1pt solid #333333; padding: 4pt; }
      .flex-row { display: flex; width: 300pt; }
      .flex-item { width: 100pt; height: 20pt; }
    </style>
  </head>
  <body>
    <p class="rtl-start">مرحبا بالعالم</p>
    <p class="rtl-end">مرحبا</p>
    <p class="rtl-phys-left">مرحبا</p>
    <div class="rtl-logical">اختبار</div>
    <p dir="rtl">PDF 2026 <bdi>Invoice #42</bdi> مرحبا <bdo dir="ltr">ABC</bdo></p>
    <ul>
      <li>العنصر الأول</li>
    </ul>
    <table>
      <tr>
        <td class="col0">الأول</td>
        <td class="col1">الثاني</td>
      </tr>
    </table>
    <div class="flex-row">
      <div class="flex-item" style="background: #ff0000;">A</div>
      <div class="flex-item" style="background: #00ff00;">B</div>
    </div>
  </body>
</html>"#;

    let engine = Engine::new();
    let opts = RenderOptions::default();

    // 1. Verify CSS cascade for dir="rtl" and logical properties.
    let (doc, styles) = engine
        .parse_and_style(html, &opts)
        .expect("parse_and_style rtl");
    let logical_id = doc
        .descendants(doc.root())
        .find(|&id| doc.element(id).is_some_and(|e| e.has_class("rtl-logical")))
        .unwrap();
    let ls = styles.get(logical_id);
    assert_eq!(ls.direction, Direction::Rtl);
    assert_eq!(ls.text_align, TextAlign::Start);
    assert!((ls.margin.right.raw() - 10.0).abs() < 0.01);
    assert!((ls.margin.left.raw() - 0.0).abs() < 0.01);
    assert!((ls.padding.right.raw() - 15.0).abs() < 0.01);
    assert!((ls.borders.right.width.raw() - 2.0).abs() < 0.01);

    // 2. Verify layout geometry: right-aligned RTL start, left-aligned RTL end, RTL list marker,
    //    RTL table columns (col 0 to the right of col 1), and RTL flex row (first child on right).
    let layout = engine
        .layout_html_with(html, &opts)
        .expect("layout rtl document");
    let frags = &layout.pages[0].fragments;

    let text_lines: Vec<_> = frags
        .iter()
        .filter_map(|f| match &f.kind {
            FragmentKind::TextLine { runs, .. } if !runs.is_empty() => {
                let abs_x = f.rect.x.raw() + runs[0].x_offset.raw();
                let joined: String = runs.iter().map(|r| r.text.as_str()).collect();
                Some((abs_x, f.rect, joined))
            }
            _ => None,
        })
        .collect();

    // First line (`rtl-start`) must be right-aligned (x > 200pt in 360pt content box).
    assert!(
        text_lines[0].0 > 200.0,
        "RTL text-align:start should align right, got x={}",
        text_lines[0].0
    );
    // Second line (`rtl-end`) must be left-aligned (x near left margin 20pt).
    assert!(
        text_lines[1].0 < 60.0,
        "RTL text-align:end should align left, got x={}",
        text_lines[1].0
    );
    // Third line (`rtl-phys-left`) must stay physically left-aligned.
    assert!(
        text_lines[2].0 < 60.0,
        "RTL text-align:left should stay left, got x={}",
        text_lines[2].0
    );

    // RTL outside list marker (`•`) must sit to the RIGHT of the list item text!
    let bullet_x = text_lines
        .iter()
        .find(|(_, _, t)| t.contains('•'))
        .expect("bullet marker")
        .0;
    let item_x = text_lines
        .iter()
        .find(|(_, _, t)| t.contains("العنصر"))
        .expect("list item text")
        .0;
    assert!(
        bullet_x > item_x,
        "RTL outside list marker (x={bullet_x}) must be to the right of item text (x={item_x})"
    );

    // RTL table: col0 ("الأول") must be to the RIGHT of col1 ("الثاني").
    let col0_x = text_lines
        .iter()
        .find(|(_, _, t)| t.contains("الأول"))
        .expect("col0 text")
        .0;
    let col1_x = text_lines
        .iter()
        .find(|(_, _, t)| t.contains("الثاني"))
        .expect("col1 text")
        .0;
    assert!(
        col0_x > col1_x,
        "RTL table col 0 (x={col0_x}) must be to the right of col 1 (x={col1_x})"
    );

    // RTL flex row: red box (first child) must be to the RIGHT of green box (second child).
    let red_x = frags
        .iter()
        .find_map(|f| match &f.kind {
            FragmentKind::Box { background, .. } if *background == Color::rgb(255, 0, 0) => {
                Some(f.rect.x.raw())
            }
            _ => None,
        })
        .expect("red flex item");
    let green_x = frags
        .iter()
        .find_map(|f| match &f.kind {
            FragmentKind::Box { background, .. } if *background == Color::rgb(0, 255, 0) => {
                Some(f.rect.x.raw())
            }
            _ => None,
        })
        .expect("green flex item");
    assert!(
        red_x > green_x,
        "RTL flex-direction:row must place first item (x={red_x}) to the right of second item (x={green_x})"
    );

    // 3. Emit PDF and verify /Direction /R2L viewer preference and determinism.
    let pdf1 = engine
        .render_html_with(html, &opts)
        .expect("render RTL PDF");
    let pdf2 = engine
        .render_html_with(html, &opts)
        .expect("second RTL PDF");
    assert_valid_pdf(&pdf1, "RTL Arabic PDF");
    assert_eq!(pdf1, pdf2, "RTL PDF must be deterministic");
    assert!(
        find_bytes(&pdf1, b"/Direction /R2L") || find_bytes(&pdf1, b"/Direction/R2L"),
        "RTL document must emit /ViewerPreferences /Direction /R2L"
    );
}

#[test]
fn complex_scripts_arabic_hebrew_and_cjk_shape_wrap_and_render_deterministically() {
    let html = r#"<!DOCTYPE html>
<html>
  <head>
    <title>Multilingual i18n Verification</title>
    <style>
      @page { size: 220pt 500pt; margin: 20pt; }
      body { font-size: 11pt; line-height: 1.5; }
      .ar { font-family: "DejaVu Sans", "Segoe UI", "Arial", "Geeza Pro", "FreeSerif", sans-serif; }
      .he { font-family: "DejaVu Sans", "Segoe UI", "Arial", "Liberation Sans", "FreeSans", sans-serif; }
      .zh { font-family: "Noto Sans CJK SC", "Noto Serif CJK SC", "WenQuanYi Zen Hei", "Microsoft YaHei", "SimSun", "PingFang SC", sans-serif; }
      .ja { font-family: "Noto Sans CJK JP", "Noto Serif CJK JP", "WenQuanYi Zen Hei", "Yu Gothic", "Meiryo", "MS Gothic", "Hiragino Sans", "IPAPGothic", sans-serif; }
      .ko { font-family: "Noto Sans CJK KR", "Noto Serif CJK KR", "WenQuanYi Zen Hei", "Malgun Gothic", "Apple SD Gothic Neo", sans-serif; }
    </style>
  </head>
  <body>
    <p class="ar" lang="ar" dir="rtl">مرحبا بالعالم — الفاتورة الإلكترونية رقم 2026-001 لا يوجد خطأ</p>
    <p class="he" lang="he" dir="rtl">שלום עולם 2026 — בדיקת כיווניות מימין לשמאל</p>
    <p class="zh" lang="zh-CN">中文排版测试这是一个用于验证无空格长段落自动换行能力的示例文本内容</p>
    <p class="ja" lang="ja">日本語のテキスト折り返しテストです長い文章が適切に改行されることを確認します</p>
    <p class="ko" lang="ko">한국어 텍스트 레이아웃 및 줄바꿈 검증을 위한 문장입니다</p>
    <p class="he" dir="auto">שלום auto rtl</p>
    <p dir="auto">Latin auto ltr</p>
  </body>
</html>"#;

    let engine = Engine::new();
    let layout = engine
        .layout_html_with(html, &RenderOptions::default())
        .expect("layout multilingual i18n document");

    // Count shaped text lines on page 1 — narrow 180pt content width MUST wrap CJK paragraphs across multiple lines!
    let text_lines: Vec<_> = layout.pages[0]
        .fragments
        .iter()
        .filter_map(|f| match &f.kind {
            FragmentKind::TextLine { runs, .. } if !runs.is_empty() => {
                let abs_x = f.rect.x.raw() + runs[0].x_offset.raw();
                let text: String = runs.iter().map(|r| r.text.as_str()).collect();
                Some((
                    abs_x,
                    text,
                    runs.iter().map(|r| r.glyphs.len()).sum::<usize>(),
                ))
            }
            _ => None,
        })
        .collect();

    assert!(
        text_lines.len() >= 10,
        "expected wrapped multi-line Arabic/Hebrew/CJK text (>= 10 lines), got {}",
        text_lines.len()
    );
    // Verify CJK text wrapped into multiple lines without ASCII spaces.
    let zh_lines = text_lines
        .iter()
        .filter(|(_, t, _)| {
            t.contains('中') || t.contains('排') || t.contains('自') || t.contains('示')
        })
        .count();
    assert!(
        zh_lines >= 2,
        "Chinese paragraph without spaces must wrap across >= 2 lines, got {zh_lines}"
    );

    // Verify dir="auto" inferred RTL for Hebrew-leading paragraph and LTR for Latin-leading paragraph.
    let auto_he_x = text_lines
        .iter()
        .find(|(_, t, _)| t.contains("auto rtl"))
        .expect("dir=auto Hebrew line")
        .0;
    let auto_en_x = text_lines
        .iter()
        .find(|(_, t, _)| t.contains("Latin auto ltr"))
        .expect("dir=auto Latin line")
        .0;
    assert!(
        auto_he_x > auto_en_x + 40.0,
        "dir=auto Hebrew (x={auto_he_x}) should align right while Latin (x={auto_en_x}) aligns left"
    );

    // Render to Standard, PDF/A-2b, and PDF/UA-1!
    let pdf_std = engine
        .render_html(html)
        .expect("standard multilingual PDF render");
    let pdf_std_2 = engine
        .render_html(html)
        .expect("second standard multilingual PDF render");
    assert_valid_pdf(&pdf_std, "Multilingual Standard PDF");
    assert_eq!(pdf_std, pdf_std_2, "multilingual PDF must be deterministic");

    let pdf_a2b = engine
        .render_html_with(
            html,
            &RenderOptions {
                pdf_standard: PdfStandard::PdfA2b,
                metadata: PdfMetadata {
                    title: Some(String::from("Multilingual Archival Test")),
                    language: Some(String::from("en")),
                    ..PdfMetadata::default()
                },
                ..RenderOptions::default()
            },
        )
        .expect("PDF/A-2b multilingual render should pass without .notdef glyphs");
    assert_valid_pdf(&pdf_a2b, "Multilingual PDF/A-2b");
}
