//! Integration tests for enterprise PDF standards (PDF/A-2a, PDF/A-3a, PDF/A-4/4f/4e)
//! and the multi-step `Document` API (inspection, page slicing/reordering, and merging).

use charta_pdf::{
    AttachmentRelationship, ChartaError, Document, Engine, PdfAttachment, PdfDateTime, PdfMetadata,
    PdfStandard, RenderOptions,
};

const FACTUR_X_XML: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<rsm:CrossIndustryInvoice xmlns:rsm="urn:un:unece:uncefact:data:standard:CrossIndustryInvoice:100">
  <rsm:ExchangedDocumentContext><rsm:GuidelineSpecifiedDocumentContextParameter><rsm:ID>urn:factur-x.eu:1p0:minimum</rsm:ID></rsm:GuidelineSpecifiedDocumentContextParameter></rsm:ExchangedDocumentContext>
</rsm:CrossIndustryInvoice>"#;

/// Compact pure-Rust SHA-256 (FIPS 180-4) for zero-dependency determinism assertions.
#[allow(clippy::many_single_char_names, clippy::too_many_lines)]
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0_u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = [0_u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn assert_deterministic_sha256(a: &[u8], b: &[u8], label: &str) {
    assert_eq!(
        sha256(a),
        sha256(b),
        "{label}: SHA-256 mismatch across renders"
    );
    assert_eq!(a, b, "{label}: PDF bytes must match identically");
}

fn assert_pdf_eof(pdf: &[u8], label: &str) {
    assert!(
        pdf.ends_with(b"%%EOF") || pdf.ends_with(b"%%EOF\n"),
        "invalid PDF EOF marker for {label}"
    );
}

#[test]
fn pdf_standard_parse_and_as_str_roundtrip() {
    let all = [
        PdfStandard::Standard,
        PdfStandard::Tagged,
        PdfStandard::PdfUa1,
        PdfStandard::PdfA2b,
        PdfStandard::PdfA2a,
        PdfStandard::PdfA3b,
        PdfStandard::PdfA3a,
        PdfStandard::PdfA4,
        PdfStandard::PdfA4f,
        PdfStandard::PdfA4e,
    ];
    for std in all {
        assert_eq!(PdfStandard::parse(std.as_str()), Some(std));
    }
    assert_eq!(PdfStandard::parse("PDF-A-2A"), Some(PdfStandard::PdfA2a));
    assert_eq!(PdfStandard::parse("a3a"), Some(PdfStandard::PdfA3a));
    assert_eq!(PdfStandard::parse("pdfa4"), Some(PdfStandard::PdfA4));
    assert_eq!(PdfStandard::parse("A4F"), Some(PdfStandard::PdfA4f));
    assert_eq!(PdfStandard::parse("pdf-a-4e"), Some(PdfStandard::PdfA4e));
    assert_eq!(PdfStandard::parse("pdf/ua-2"), None);
    assert!(PdfStandard::PdfA2a.enables_tagging());
    assert!(PdfStandard::PdfA3a.enables_tagging());
    assert!(PdfStandard::PdfA4.is_pdf_a());
    assert!(PdfStandard::PdfA4.is_pdf_2_0());
    assert!(PdfStandard::PdfA4f.is_pdf_2_0());
    assert!(PdfStandard::PdfA4e.is_pdf_2_0());
    assert!(!PdfStandard::PdfA3a.is_pdf_2_0());
}

#[test]
fn emits_deterministic_pdf_a2a_and_enforces_constraints() {
    let engine = Engine::new();
    let html = r#"<!DOCTYPE html>
        <html lang="en">
          <head>
            <title>Archival Accessible Report</title>
            <meta name="author" content="Charta Compliance">
          </head>
          <body>
            <h1>Annual Filing</h1>
            <p>PDF/A-2a combines ISO 19005-2 archival guarantees with logical structure tagging.</p>
            <table>
              <thead><tr><th scope="col">Item</th><th scope="col">Value</th></tr></thead>
              <tbody><tr><td>Revenue</td><td>1000</td></tr></tbody>
            </table>
          </body>
        </html>"#;

    let opts = RenderOptions {
        pdf_standard: PdfStandard::PdfA2a,
        creation_date: Some(PdfDateTime::utc(2026, 12, 23, 9, 0, 0)),
        ..RenderOptions::default()
    };

    let pdf1 = engine.render_html_with(html, &opts).unwrap();
    let pdf2 = engine.render_html_with(html, &opts).unwrap();
    assert!(pdf1.starts_with(b"%PDF-1."));
    assert_pdf_eof(&pdf1, "PDF/A-2a");
    assert_deterministic_sha256(&pdf1, &pdf2, "PDF/A-2a");

    let text = String::from_utf8_lossy(&pdf1);
    assert!(text.contains("/StructTreeRoot"), "PDF/A-2a must be tagged");
    assert!(
        text.contains("/OutputIntents"),
        "PDF/A-2a must embed sRGB OutputIntent"
    );
    assert!(
        text.contains("pdfaid:part>2</pdfaid:part"),
        "expected pdfaid:part=2"
    );
    assert!(
        text.contains("pdfaid:conformance>A</pdfaid:conformance"),
        "expected pdfaid:conformance=A"
    );

    // Negative: missing `<html lang>` must fail PDF/A-2a validation.
    let no_lang = "<html><head><title>No Lang</title></head><body><p>Hello</p></body></html>";
    let err = engine.render_html_with(no_lang, &opts).unwrap_err();
    assert!(
        matches!(err, ChartaError::Pdf(_)) && err.to_string().contains("language"),
        "expected validation error for missing lang, got {err:?}"
    );

    // Negative: embedded attachment is forbidden in PDF/A-2a.
    let mut with_att = opts;
    with_att
        .attachments
        .push(PdfAttachment::factur_x(FACTUR_X_XML));
    let err = engine.render_html_with(html, &with_att).unwrap_err();
    assert!(
        matches!(err, ChartaError::Pdf(_)) && err.to_string().contains("forbidden"),
        "expected validation error for attachment in PDF/A-2a, got {err:?}"
    );
}

#[test]
fn emits_deterministic_pdf_a3a_with_factur_x_attachment() {
    let engine = Engine::new();
    let html = r#"<!DOCTYPE html>
        <html lang="en">
          <head><title>Invoice 2026-0042</title></head>
          <body>
            <h1>Invoice #2026-0042</h1>
            <p>Accessible PDF/A-3a hybrid electronic invoice with embedded Factur-X XML.</p>
            <p><a href="https://example.com/terms">Payment Terms</a></p>
          </body>
        </html>"#;

    let opts = RenderOptions {
        pdf_standard: PdfStandard::PdfA3a,
        creation_date: Some(PdfDateTime::utc(2026, 12, 23, 10, 30, 0)),
        attachments: vec![PdfAttachment::factur_x(FACTUR_X_XML)],
        ..RenderOptions::default()
    };

    let pdf1 = engine.render_html_with(html, &opts).unwrap();
    let pdf2 = engine.render_html_with(html, &opts).unwrap();
    assert!(pdf1.starts_with(b"%PDF-1."));
    assert_pdf_eof(&pdf1, "PDF/A-3a Factur-X");
    assert_deterministic_sha256(&pdf1, &pdf2, "PDF/A-3a Factur-X");

    let text = String::from_utf8_lossy(&pdf1);
    assert!(text.contains("/StructTreeRoot"), "PDF/A-3a must be tagged");
    assert!(text.contains("pdfaid:part>3</pdfaid:part"));
    assert!(text.contains("pdfaid:conformance>A</pdfaid:conformance"));
    assert!(text.contains("factur-x.xml"));
    assert!(text.contains("/AFRelationship"));
    assert!(text.contains("/Alternative"));

    // Negative: missing `<html lang>` fails PDF/A-3a validation.
    let no_lang = "<html><head><title>No Lang</title></head><body><p>Hello</p></body></html>";
    let err = engine.render_html_with(no_lang, &opts).unwrap_err();
    assert!(matches!(err, ChartaError::Pdf(_)) && err.to_string().contains("language"));
}

#[test]
fn emits_deterministic_pdf_a4_a4f_and_a4e_as_pdf_2_0() {
    let engine = Engine::new();
    let html = r#"<!DOCTYPE html>
        <html lang="en">
          <head><title>PDF 2.0 Archive</title></head>
          <body>
            <h1>ISO 19005-4 Archival Document</h1>
            <p>Serialized natively as PDF 2.0 without the deprecated Info dictionary.</p>
          </body>
        </html>"#;

    // 1. PDF/A-4 (forbids embedded files).
    let plain_opts = RenderOptions {
        pdf_standard: PdfStandard::PdfA4,
        creation_date: Some(PdfDateTime::utc(2026, 12, 23, 12, 0, 0)),
        ..RenderOptions::default()
    };
    let plain_pdf_1 = engine.render_html_with(html, &plain_opts).unwrap();
    let plain_pdf_2 = engine.render_html_with(html, &plain_opts).unwrap();
    assert!(
        plain_pdf_1.starts_with(b"%PDF-2.0"),
        "PDF/A-4 must emit %PDF-2.0 header"
    );
    assert_pdf_eof(&plain_pdf_1, "PDF/A-4");
    assert_deterministic_sha256(&plain_pdf_1, &plain_pdf_2, "PDF/A-4");
    let plain_text = String::from_utf8_lossy(&plain_pdf_1);
    assert!(plain_text.contains("pdfaid:part>4</pdfaid:part"));
    assert!(plain_text.contains("pdfaid:rev>2020</pdfaid:rev"));
    assert!(plain_text.contains("/OutputIntents"));
    assert!(
        !plain_text.contains("/Info "),
        "PDF/A-4 must omit the deprecated trailer /Info dictionary"
    );

    let mut plain_with_att = plain_opts.clone();
    plain_with_att
        .attachments
        .push(PdfAttachment::factur_x(FACTUR_X_XML));
    let err = engine.render_html_with(html, &plain_with_att).unwrap_err();
    assert!(matches!(err, ChartaError::Pdf(_)) && err.to_string().contains("forbidden"));

    // 2. PDF/A-4f (with Factur-X attachment).
    let files_opts = RenderOptions {
        pdf_standard: PdfStandard::PdfA4f,
        creation_date: Some(PdfDateTime::utc(2026, 12, 23, 12, 0, 0)),
        attachments: vec![PdfAttachment::factur_x(FACTUR_X_XML)],
        ..RenderOptions::default()
    };
    let files_pdf_1 = engine.render_html_with(html, &files_opts).unwrap();
    let files_pdf_2 = engine.render_html_with(html, &files_opts).unwrap();
    assert!(files_pdf_1.starts_with(b"%PDF-2.0"));
    assert_pdf_eof(&files_pdf_1, "PDF/A-4f");
    assert_deterministic_sha256(&files_pdf_1, &files_pdf_2, "PDF/A-4f");
    let files_text = String::from_utf8_lossy(&files_pdf_1);
    assert!(files_text.contains("pdfaid:part>4</pdfaid:part"));
    assert!(files_text.contains("pdfaid:rev>2020</pdfaid:rev"));
    assert!(files_text.contains("pdfaid:conformance>F</pdfaid:conformance"));
    assert!(files_text.contains("factur-x.xml"));
    assert!(files_text.contains("/AFRelationship"));

    // 3. PDF/A-4e (engineering profile with supplemental CAD-style attachment).
    let eng_opts = RenderOptions {
        pdf_standard: PdfStandard::PdfA4e,
        creation_date: Some(PdfDateTime::utc(2026, 12, 23, 12, 0, 0)),
        attachments: vec![
            PdfAttachment::new("spec.json", br#"{"unit":"mm"}"#.to_vec())
                .with_mime_type("application/json")
                .with_description("Engineering specification metadata")
                .with_relationship(AttachmentRelationship::Supplement),
        ],
        ..RenderOptions::default()
    };
    let eng_pdf_1 = engine.render_html_with(html, &eng_opts).unwrap();
    let eng_pdf_2 = engine.render_html_with(html, &eng_opts).unwrap();
    assert!(eng_pdf_1.starts_with(b"%PDF-2.0"));
    assert_pdf_eof(&eng_pdf_1, "PDF/A-4e");
    assert_deterministic_sha256(&eng_pdf_1, &eng_pdf_2, "PDF/A-4e");
    let eng_text = String::from_utf8_lossy(&eng_pdf_1);
    assert!(eng_text.contains("pdfaid:part>4</pdfaid:part"));
    assert!(eng_text.contains("pdfaid:conformance>E</pdfaid:conformance"));
    assert!(eng_text.contains("spec.json"));
}

#[test]
fn document_inspection_and_page_slicing_remap_links_bookmarks_and_tags() {
    let engine = Engine::new();
    let html = r##"<!DOCTYPE html>
        <html lang="en">
          <head>
            <title>Three Page Manual</title>
            <meta name="author" content="Charta Docs">
            <style>
              @page { size: A4; margin: 36pt 40pt; }
              @page wide { size: letter landscape; margin: 24pt; }
              .p2 { break-before: page; page: wide; }
              .p3 { break-before: page; }
            </style>
          </head>
          <body>
            <h1 id="intro">Chapter 1: Intro</h1>
            <p><a href="#summary">Jump to Summary</a></p>
            <p><a href="#details">Jump to Details</a></p>
            <div class="p2">
              <h2 id="details">Chapter 2: Wide Table</h2>
              <p>Landscape page body.</p>
            </div>
            <div class="p3">
              <h1 id="summary">Chapter 3: Summary</h1>
              <p><a href="#summary">Self link</a></p>
            </div>
          </body>
        </html>"##;

    let opts = RenderOptions {
        pdf_standard: PdfStandard::PdfA2a,
        creation_date: Some(PdfDateTime::utc(2026, 12, 23, 8, 0, 0)),
        ..RenderOptions::default()
    };

    let doc = engine.render_document_with(html, &opts).unwrap();
    assert_eq!(doc.page_count(), 3);
    assert_eq!(doc.title(), Some("Three Page Manual"));
    assert_eq!(doc.metadata().language.as_deref(), Some("en"));
    assert_eq!(doc.metadata().authors, vec!["Charta Docs"]);
    assert_eq!(doc.pdf_standard(), PdfStandard::PdfA2a);
    assert_eq!(doc.bookmarks().len(), 3);
    assert_eq!(doc.anchors().len(), 3);

    // Inspect page geometry & fragment bounds.
    let pages = doc.pages();
    assert_eq!(pages[0].index, 0);
    assert_eq!(pages[0].page_number, 1);
    assert!((pages[0].width - 595.28).abs() < 0.5);
    assert!((pages[0].height - 841.89).abs() < 0.5);
    assert!((pages[0].margin.top.raw() - 36.0).abs() < 0.05);
    assert!((pages[0].content_bounds.width.raw() - (595.28 - 80.0)).abs() < 0.5);
    assert_ne!(pages[0].fragment_bounds, []);

    assert_eq!(pages[1].page_name.as_deref(), Some("wide"));
    assert!((pages[1].width - 792.0).abs() < 0.5);
    assert!((pages[1].height - 612.0).abs() < 0.5);

    // Full PDF determinism matches direct render_html_with.
    let full_pdf_a = doc.to_pdf().unwrap();
    let full_pdf_b = doc.to_pdf().unwrap();
    assert_deterministic_sha256(&full_pdf_a, &full_pdf_b, "Document::to_pdf");
    let direct_pdf = engine.render_html_with(html, &opts).unwrap();
    assert_deterministic_sha256(&full_pdf_a, &direct_pdf, "Document vs render_html_with");

    // Slice & reorder pages: keep page 2 (summary) then page 0 (intro), dropping page 1 (details).
    let sliced = doc.slice_pages(&[2, 0]).unwrap();
    assert_eq!(sliced.page_count(), 2);
    assert_eq!(sliced.pages()[0].index, 0);
    assert_eq!(sliced.pages()[0].page_number, 1);
    assert_eq!(sliced.pages()[1].index, 1);
    assert_eq!(sliced.pages()[1].page_number, 2);

    // Bookmarks on kept pages are remapped; bookmark on dropped page 1 is removed.
    let bm_map: Vec<(&str, usize)> = sliced
        .bookmarks()
        .iter()
        .map(|b| (b.title.as_str(), b.page_index))
        .collect();
    assert!(bm_map.contains(&("Chapter 1: Intro", 1)));
    assert!(bm_map.contains(&("Chapter 3: Summary", 0)));
    assert!(!bm_map.iter().any(|(t, _)| t.contains("Wide Table")));

    // Anchors remapped identically.
    assert!(
        sliced
            .anchors()
            .iter()
            .any(|a| a.name == "summary" && a.page_index == 0)
    );
    assert!(
        sliced
            .anchors()
            .iter()
            .any(|a| a.name == "intro" && a.page_index == 1)
    );
    assert!(!sliced.anchors().iter().any(|a| a.name == "details"));

    let sliced_pdf_1 = sliced.to_pdf().unwrap();
    let sliced_pdf_2 = doc.to_pdf_pages(&[2, 0]).unwrap();
    assert_pdf_eof(&sliced_pdf_1, "sliced PDF/A-2a");
    assert_deterministic_sha256(&sliced_pdf_1, &sliced_pdf_2, "sliced PDF/A-2a");
    let sliced_text = String::from_utf8_lossy(&sliced_pdf_1);
    assert!(sliced_text.contains("/Count 2"));
    assert!(sliced_text.contains("/StructTreeRoot"));
    assert!(!sliced_text.contains("details"));

    // Duplicating a page is valid and deterministic.
    let dup_pdf_1 = doc.to_pdf_pages(&[0, 0]).unwrap();
    let dup_pdf_2 = doc.to_pdf_pages(&[0, 0]).unwrap();
    assert_deterministic_sha256(&dup_pdf_1, &dup_pdf_2, "duplicated page PDF/A-2a");
    assert!(String::from_utf8_lossy(&dup_pdf_1).contains("/Count 2"));

    // Empty and out-of-range slices return errors.
    let err = doc.slice_pages(&[]).unwrap_err();
    assert!(matches!(err, ChartaError::Pdf(_)) && err.to_string().contains("zero pages"));
    let err = doc.slice_pages(&[99]).unwrap_err();
    assert!(matches!(err, ChartaError::Pdf(_)) && err.to_string().contains("out of range"));
}

#[test]
#[allow(clippy::too_many_lines)]
fn document_merge_preserves_mixed_sizes_remaps_bookmarks_and_disambiguates_collisions() {
    let engine = Engine::new();

    let a4_html = r##"<!DOCTYPE html>
        <html lang="en">
          <head>
            <title>Packet Cover</title>
            <style>@page { size: A4; margin: 36pt; }</style>
          </head>
          <body>
            <h1 id="top">Cover Page</h1>
            <p><a href="#top">Back to top</a></p>
            <table>
              <thead><tr><th id="h1" scope="col">Col</th></tr></thead>
              <tbody><tr><td headers="h1">A4 Data</td></tr></tbody>
            </table>
          </body>
        </html>"##;

    let letter_html = r##"<!DOCTYPE html>
        <html lang="de">
          <head>
            <title>Appendix Sheet</title>
            <style>
              @page { size: letter landscape; margin: 28pt; }
              .next { break-before: page; }
            </style>
          </head>
          <body>
            <h1 id="top">Anhang A</h1>
            <p><a href="#end">Zum Ende</a></p>
            <table>
              <thead><tr><th id="h1" scope="col">Spalte</th></tr></thead>
              <tbody><tr><td headers="h1">Letter Data</td></tr></tbody>
            </table>
            <div class="next">
              <h2 id="end">Anhang B</h2>
              <p>Final landscape sheet.</p>
            </div>
          </body>
        </html>"##;

    let opts_a4 = RenderOptions {
        pdf_standard: PdfStandard::PdfA2a,
        creation_date: Some(PdfDateTime::utc(2026, 12, 23, 14, 0, 0)),
        metadata: PdfMetadata {
            authors: vec![String::from("Alice")],
            keywords: vec![String::from("report")],
            ..PdfMetadata::default()
        },
        ..RenderOptions::default()
    };
    let opts_letter = RenderOptions {
        pdf_standard: PdfStandard::PdfA3b,
        creation_date: Some(PdfDateTime::utc(2026, 12, 23, 14, 5, 0)),
        metadata: PdfMetadata {
            authors: vec![String::from("Alice"), String::from("Bob")],
            keywords: vec![String::from("appendix")],
            ..PdfMetadata::default()
        },
        attachments: vec![PdfAttachment::factur_x(FACTUR_X_XML)],
        ..RenderOptions::default()
    };

    let doc_a4 = engine.render_document_with(a4_html, &opts_a4).unwrap();
    let doc_letter = engine
        .render_document_with(letter_html, &opts_letter)
        .unwrap();

    // Merging PdfA2a + PdfA3b promotes cleanly to PdfA3a (tagged archival + Factur-X attachments).
    let merged = Document::merge(&[&doc_a4, &doc_letter]).unwrap();
    assert_eq!(merged.pdf_standard(), PdfStandard::PdfA3a);
    assert_eq!(merged.page_count(), 3);
    assert_eq!(merged.title(), Some("Packet Cover"));
    assert_eq!(merged.metadata().authors, vec!["Alice", "Bob"]);
    assert_eq!(merged.metadata().keywords, vec!["report", "appendix"]);
    assert_eq!(merged.attachments().len(), 1);

    // Mixed page sizes preserved per page.
    assert!((merged.pages()[0].width - 595.28).abs() < 0.5);
    assert!((merged.pages()[0].height - 841.89).abs() < 0.5);
    assert!((merged.pages()[1].width - 792.0).abs() < 0.5);
    assert!((merged.pages()[1].height - 612.0).abs() < 0.5);
    assert!((merged.pages()[2].width - 792.0).abs() < 0.5);
    assert!((merged.pages()[2].height - 612.0).abs() < 0.5);

    // Bookmarks re-indexed accurately across documents.
    let bm_pages: Vec<(&str, usize)> = merged
        .bookmarks()
        .iter()
        .map(|b| (b.title.as_str(), b.page_index))
        .collect();
    assert_eq!(
        bm_pages,
        vec![("Cover Page", 0), ("Anhang A", 1), ("Anhang B", 2)]
    );

    // Colliding anchor `id="top"` disambiguated deterministically.
    let anchor_names: Vec<(&str, usize)> = merged
        .anchors()
        .iter()
        .map(|a| (a.name.as_str(), a.page_index))
        .collect();
    assert!(anchor_names.contains(&("top", 0)));
    assert!(anchor_names.contains(&("top-doc2", 1)));
    assert!(anchor_names.contains(&("end", 2)));

    let pdf1 = merged.to_pdf().unwrap();
    let pdf2 = Document::merge_to_pdf(&[&doc_a4, &doc_letter]).unwrap();
    assert!(pdf1.starts_with(b"%PDF-1."));
    assert_pdf_eof(&pdf1, "merged PDF/A-3a");
    assert_deterministic_sha256(&pdf1, &pdf2, "merged PDF/A-3a");

    let text = String::from_utf8_lossy(&pdf1);
    assert!(text.contains("/Count 3"));
    assert!(text.contains("/StructTreeRoot"));
    assert!(text.contains("pdfaid:part>3</pdfaid:part"));
    assert!(text.contains("pdfaid:conformance>A</pdfaid:conformance"));
    assert!(text.contains("factur-x.xml"));
    assert!(text.contains("top-doc2"));
    assert!(text.contains("/Part"));

    // Merging same-filename attachments with distinct payloads disambiguates filename cleanly.
    let doc_att_a = engine
        .render_document_with(
            a4_html,
            &RenderOptions {
                pdf_standard: PdfStandard::PdfA3a,
                attachments: vec![
                    PdfAttachment::new("data.xml", b"<a/>".to_vec())
                        .with_mime_type("text/xml")
                        .with_description("First payload"),
                ],
                ..RenderOptions::default()
            },
        )
        .unwrap();
    let doc_att_b = engine
        .render_document_with(
            a4_html,
            &RenderOptions {
                pdf_standard: PdfStandard::PdfA3a,
                attachments: vec![
                    PdfAttachment::new("data.xml", b"<b/>".to_vec())
                        .with_mime_type("text/xml")
                        .with_description("Second payload"),
                ],
                ..RenderOptions::default()
            },
        )
        .unwrap();
    let merged_att = Document::merge(&[&doc_att_a, &doc_att_b]).unwrap();
    assert_eq!(merged_att.attachments().len(), 2);
    assert_eq!(merged_att.attachments()[0].filename, "data.xml");
    assert_eq!(merged_att.attachments()[1].filename, "data-2.xml");
    let merged_att_pdf = merged_att.to_pdf().unwrap();
    let merged_att_text = String::from_utf8_lossy(&merged_att_pdf);
    assert!(merged_att_text.contains("data.xml"));
    assert!(merged_att_text.contains("data-2.xml"));

    // `Engine::merge_htmls` convenience method is deterministic.
    let batch_opts = RenderOptions {
        pdf_standard: PdfStandard::Standard,
        ..RenderOptions::default()
    };
    let merged_batch_1 = engine
        .merge_htmls(&[a4_html, letter_html], &batch_opts)
        .unwrap();
    let merged_batch_2 = engine
        .merge_htmls(&[a4_html, letter_html], &batch_opts)
        .unwrap();
    assert_deterministic_sha256(&merged_batch_1, &merged_batch_2, "Engine::merge_htmls");
    assert!(String::from_utf8_lossy(&merged_batch_1).contains("/Count 3"));

    // Empty merge returns EmptyDocument.
    let err = Document::merge(&[]).unwrap_err();
    assert!(matches!(err, ChartaError::Pdf(_)) && err.to_string().contains("zero pages"));
}
