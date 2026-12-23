//! End-to-end Milestone 14 real-world template test suite.
//!
//! Verifies layout geometry, accessibility (PDF/UA-1), archival conformance
//! (PDF/A-2b & PDF/A-3b with Factur-X XML), and byte-for-byte determinism across
//! all four reusable HTML+CSS templates in `templates/`:
//! 1. `invoice-factur-x.html` (+ `invoice-factur-x.xml`)
//! 2. `multipage-report.html`
//! 3. `resume.html`
//! 4. `rtl-i18n-document.html`

use std::fs;
use std::path::{Path, PathBuf};

use charta_css::Direction;
use charta_layout::{Fragment, FragmentKind, ImageSource, PageFragment};
use charta_pdf::{
    ArtifactKind, Engine, FragmentTag, PdfAttachment, PdfStandard, RenderOptions, StructRole,
};

fn templates_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates")
}

fn load_template(name: &str) -> String {
    let path = templates_dir().join(name);
    fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("failed to read template {}: {err}", path.display()))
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

fn assert_pdf_ua1_markers(pdf: &[u8], label: &str) {
    assert!(
        find_bytes(pdf, b"/StructTreeRoot"),
        "{label}: missing /StructTreeRoot"
    );
    assert!(find_bytes(pdf, b"/MarkInfo"), "{label}: missing /MarkInfo");
    assert!(
        find_bytes(pdf, b"<pdfuaid:part>1</pdfuaid:part>")
            || find_bytes(pdf, b"pdfuaid:part=\"1\""),
        "{label}: missing pdfuaid:part=1 in XMP metadata"
    );
}

fn assert_pdf_a_markers(pdf: &[u8], part: u8, label: &str) {
    let part_tag = format!("<pdfaid:part>{part}</pdfaid:part>");
    let part_attr = format!("pdfaid:part=\"{part}\"");
    assert!(
        find_bytes(pdf, part_tag.as_bytes()) || find_bytes(pdf, part_attr.as_bytes()),
        "{label}: missing pdfaid:part={part} in XMP metadata"
    );
    assert!(
        find_bytes(pdf, b"<pdfaid:conformance>B</pdfaid:conformance>")
            || find_bytes(pdf, b"pdfaid:conformance=\"B\""),
        "{label}: missing pdfaid:conformance=B in XMP metadata"
    );
    assert!(
        find_bytes(pdf, b"/OutputIntents") && find_bytes(pdf, b"/GTS_PDFA1"),
        "{label}: missing /OutputIntents /GTS_PDFA1"
    );
}

/// Extracts `(abs_x, abs_y, width, height, text)` for every non-empty text line on a page.
fn page_text_lines(page: &PageFragment) -> Vec<(f32, f32, f32, f32, String)> {
    page.fragments
        .iter()
        .filter_map(|frag| match &frag.kind {
            FragmentKind::TextLine { runs, .. } if !runs.is_empty() => {
                let abs_x = frag.rect.x.raw() + runs[0].x_offset.raw();
                let joined: String = runs.iter().map(|r| r.text.as_str()).collect();
                Some((
                    abs_x,
                    frag.rect.y.raw(),
                    frag.rect.width.raw(),
                    frag.rect.height.raw(),
                    joined,
                ))
            }
            _ => None,
        })
        .collect()
}

fn count_svg_fragments(pages: &[PageFragment]) -> usize {
    pages
        .iter()
        .flat_map(|p| &p.fragments)
        .filter(|f: &&Fragment| {
            matches!(
                f.kind,
                FragmentKind::Image {
                    source: ImageSource::Svg(_),
                    ..
                }
            )
        })
        .count()
}

#[test]
#[allow(clippy::too_many_lines)]
fn template_invoice_factur_x_geometry_profiles_and_determinism() {
    let html = load_template("invoice-factur-x.html");
    let xml =
        fs::read(templates_dir().join("invoice-factur-x.xml")).expect("read invoice-factur-x.xml");

    let engine = Engine::new();
    let base_opts = RenderOptions {
        base_dir: Some(templates_dir()),
        ..RenderOptions::default()
    };

    // 1. Verify layout geometry on A4 page.
    let layout = engine
        .layout_html_with(
            &html,
            &RenderOptions {
                pdf_standard: PdfStandard::PdfUa1,
                ..base_opts.clone()
            },
        )
        .expect("layout invoice template");
    assert_eq!(
        layout.pages.len(),
        1,
        "commercial invoice template should fit cleanly on 1 A4 page"
    );
    let page = &layout.pages[0];
    assert!(
        (page.style.size.width.raw() - 595.28).abs() < 1.0
            && (page.style.size.height.raw() - 841.89).abs() < 1.0,
        "expected A4 page dimensions, got {}x{}",
        page.style.size.width.raw(),
        page.style.size.height.raw()
    );

    // Inline SVG brand emblem must be laid out with non-zero box.
    assert!(
        count_svg_fragments(&layout.pages) >= 1,
        "expected inline SVG brand emblem fragment in invoice"
    );

    let lines = page_text_lines(page);
    let brand = lines
        .iter()
        .find(|l| l.4.contains("Charta Document Systems GmbH"))
        .expect("brand heading line");
    let inv_num = lines
        .iter()
        .find(|l| l.4.contains("INV-2026-0842"))
        .expect("invoice number line");
    assert!(
        inv_num.0 > brand.0 + 140.0,
        "Flexbox invoice badge (x={}) must sit to the right of brand block (x={})",
        inv_num.0,
        brand.0
    );

    // Table header column alignment: Description < Qty < Unit Price < Net Total.
    let col_desc = lines
        .iter()
        .find(|l| l.4.trim().eq_ignore_ascii_case("description"))
        .expect("Description header");
    let col_qty = lines
        .iter()
        .find(|l| l.4.trim().eq_ignore_ascii_case("qty"))
        .expect("Qty header");
    let col_price = lines
        .iter()
        .find(|l| l.4.trim().eq_ignore_ascii_case("unit price"))
        .expect("Unit Price header");
    let col_total = lines
        .iter()
        .find(|l| l.4.trim().eq_ignore_ascii_case("net total"))
        .expect("Net Total header");
    assert!(
        col_desc.0 < col_qty.0 && col_qty.0 < col_price.0 && col_price.0 < col_total.0,
        "table columns must progress left-to-right: desc={} qty={} price={} total={}",
        col_desc.0,
        col_qty.0,
        col_price.0,
        col_total.0
    );

    // Grand total must appear strictly below the last line item.
    let last_item = lines
        .iter()
        .find(|l| l.4.contains("€1,550.00"))
        .expect("last line item");
    let grand_total = lines
        .iter()
        .find(|l| l.4.contains("Total Amount Due"))
        .expect("Total Amount Due row");
    assert!(
        grand_total.1 > last_item.1 + last_item.3,
        "grand total (y={}) must sit below last line item (bottom={})",
        grand_total.1,
        last_item.1 + last_item.3
    );

    // Running footer in bottom margin.
    let footer_page = lines
        .iter()
        .find(|l| l.4.contains("Page 1 of 1"))
        .expect("running footer page counter");
    assert!(
        footer_page.1 > 775.0,
        "running footer should render inside bottom margin, got y={}",
        footer_page.1
    );

    // Verify PDF/UA structure tree roles on invoice.
    let struct_tree = &layout.struct_tree;
    assert!(
        struct_tree
            .nodes
            .iter()
            .any(|n| matches!(n.role, StructRole::Table { .. })),
        "invoice must emit Table structure node"
    );
    assert!(
        struct_tree
            .nodes
            .iter()
            .any(|n| matches!(n.role, StructRole::TH { .. })),
        "invoice must emit TH structure node"
    );
    assert!(
        struct_tree
            .nodes
            .iter()
            .any(|n| matches!(n.role, StructRole::Figure)),
        "invoice SVG emblem must emit Figure structure node"
    );

    // 2. Render PDF/A-3b via declarative <link rel="attachment"> (base_dir enabled) and check determinism.
    let a3b_opts = RenderOptions {
        pdf_standard: PdfStandard::PdfA3b,
        base_dir: Some(templates_dir()),
        ..RenderOptions::default()
    };
    let a3b_1 = engine
        .render_html_with(&html, &a3b_opts)
        .expect("PDF/A-3b invoice via <link rel=attachment>");
    let a3b_2 = engine
        .render_html_with(&html, &a3b_opts)
        .expect("second PDF/A-3b invoice render");
    assert_valid_pdf(&a3b_1, "invoice PDF/A-3b");
    assert_eq!(a3b_1, a3b_2, "invoice PDF/A-3b must be deterministic");
    assert_pdf_a_markers(&a3b_1, 3, "invoice PDF/A-3b");
    assert!(
        find_bytes(&a3b_1, b"/EmbeddedFiles")
            && find_bytes(&a3b_1, b"/AF")
            && find_bytes(&a3b_1, b"factur-x.xml")
            && find_bytes(&a3b_1, b"/Alternative"),
        "invoice PDF/A-3b must embed factur-x.xml with /AF and /Alternative"
    );
    assert!(
        find_bytes(&a3b_1, b"2026-12-22T10:00:00Z"),
        "invoice PDF/A-3b must preserve deterministic dcterms.created date"
    );

    // 3. Render PDF/A-3b via explicit PdfAttachment::factur_x (base_dir = None, sandbox/WASM pattern).
    let explicit_a3b_opts = RenderOptions {
        pdf_standard: PdfStandard::PdfA3b,
        base_dir: None,
        attachments: vec![PdfAttachment::factur_x(xml)],
        ..RenderOptions::default()
    };
    let a3b_explicit = engine
        .render_html_with(&html, &explicit_a3b_opts)
        .expect("PDF/A-3b invoice via explicit PdfAttachment::factur_x");
    assert_valid_pdf(&a3b_explicit, "invoice PDF/A-3b explicit attachment");
    assert_pdf_a_markers(&a3b_explicit, 3, "invoice PDF/A-3b explicit");
    assert!(find_bytes(&a3b_explicit, b"factur-x.xml"));

    // 4. Render PDF/UA-1 (accessible invoice) and verify determinism.
    let ua_opts = RenderOptions {
        pdf_standard: PdfStandard::PdfUa1,
        base_dir: None,
        ..RenderOptions::default()
    };
    let ua_1 = engine
        .render_html_with(&html, &ua_opts)
        .expect("invoice PDF/UA-1");
    let ua_2 = engine
        .render_html_with(&html, &ua_opts)
        .expect("second invoice PDF/UA-1");
    assert_valid_pdf(&ua_1, "invoice PDF/UA-1");
    assert_eq!(ua_1, ua_2, "invoice PDF/UA-1 must be deterministic");
    assert_pdf_ua1_markers(&ua_1, "invoice PDF/UA-1");
}

#[test]
#[allow(clippy::too_many_lines)]
fn template_multipage_report_toc_footnotes_tables_svg_and_profiles() {
    let html = load_template("multipage-report.html");
    let engine = Engine::new();

    let ua_opts = RenderOptions {
        pdf_standard: PdfStandard::PdfUa1,
        ..RenderOptions::default()
    };
    let layout = engine
        .layout_html_with(&html, &ua_opts)
        .expect("layout multipage report");

    // 1. Multi-page pagination: cover + 4 sections with a multi-page financial table -> >= 5 pages.
    assert!(
        layout.pages.len() >= 5,
        "expected >= 5 pages for multi-page report (cover + chapters + paginated table), got {}",
        layout.pages.len()
    );

    // 2. Named cover page suppresses running header; Page 2 renders running header & string-set section title.
    let p1_lines = page_text_lines(&layout.pages[0]);
    let p2_lines = page_text_lines(&layout.pages[1]);
    assert!(
        !p1_lines
            .iter()
            .any(|l| l.4.contains("Meridian Systems · 2026 Annual Report")),
        "named @page cover must suppress running @top-left header"
    );
    assert!(
        p2_lines
            .iter()
            .any(|l| l.4.contains("Meridian Systems · 2026 Annual Report")),
        "page 2 must display @top-left running header"
    );
    assert!(
        p2_lines
            .iter()
            .any(|l| l.4.contains("1. Executive Summary")),
        "page 2 must populate @top-right string-set section heading"
    );

    // 3. ToC on page 1 contains dotted leaders and resolved target-counter page numbers >= 2.
    let toc_exec = p1_lines
        .iter()
        .find(|l| l.4.contains("1. Executive Summary"))
        .expect("ToC entry for section 1");
    assert!(
        toc_exec.4.contains("...") && toc_exec.4.trim().ends_with('2'),
        "ToC entry must contain dotted leader and resolved page number 2, got: {:?}",
        toc_exec.4
    );
    let toc_outlook = p1_lines
        .iter()
        .find(|l| l.4.contains("4. 2027 Strategic Roadmap"))
        .expect("ToC entry for section 4");
    let trailing_digits: String = toc_outlook
        .4
        .trim()
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    let outlook_page_num: usize = trailing_digits.parse().unwrap_or_else(|_| {
        panic!(
            "expected numeric target-counter page number on final ToC entry, got: {:?}",
            toc_outlook.4
        )
    });
    assert_eq!(
        outlook_page_num,
        layout.pages.len(),
        "final ToC target-counter must match final page count"
    );

    // 4. CSS GCPM footnotes on page 2 sit below body text without overlap.
    let fn_box = layout.pages[1]
        .fragments
        .iter()
        .find(|f| {
            matches!(
                f.kind,
                FragmentKind::Box { borders, .. } if borders.top.width.raw() > 0.5 && f.rect.y.raw() > 500.0
            )
        })
        .expect("expected bottom @footnote area box on page 2");
    let body_line_above_fn = p2_lines
        .iter()
        .find(|l| l.4.contains("Customer retention rose"))
        .expect("body paragraph on page 2");
    assert!(
        body_line_above_fn.1 + body_line_above_fn.3 <= fn_box.rect.y.raw() + 1.0,
        "page 2 body bottom ({}) overlapped @footnote top ({})",
        body_line_above_fn.1 + body_line_above_fn.3,
        fn_box.rect.y.raw()
    );
    assert!(
        p2_lines.iter().any(|l| l.4.contains("ISO 19005-2")),
        "expected footnote text on page 2"
    );

    // 5. Repeating <thead> across multiple pages of Table 1.
    let thead_pages: Vec<usize> = layout
        .pages
        .iter()
        .enumerate()
        .filter(|(_, p)| {
            page_text_lines(p)
                .iter()
                .any(|l| l.4.to_ascii_lowercase().contains("business segment"))
        })
        .map(|(idx, _)| idx + 1)
        .collect();
    assert!(
        thead_pages.len() >= 2,
        "expected repeating table <thead> across >= 2 pages, found on pages {thead_pages:?}"
    );
    // Repeated <thead> continuation fragments and running margin boxes should be tagged as Artifacts.
    let has_pagination_artifacts = layout.pages.iter().flat_map(|p| &p.fragments).any(|f| {
        matches!(
            f.tag,
            FragmentTag::Artifact(
                ArtifactKind::Header | ArtifactKind::Footer | ArtifactKind::PageNumber
            )
        )
    });
    assert!(
        has_pagination_artifacts,
        "expected PDF/UA pagination/header/footer artifact tags"
    );

    // 6. SVG charts + cover emblem: at least 3 SVG fragments across the document.
    assert!(
        count_svg_fragments(&layout.pages) >= 3,
        "expected >= 3 inline SVG fragments (logo + bar chart + line chart), got {}",
        count_svg_fragments(&layout.pages)
    );

    // 7. Render Standard, PDF/UA-1, and PDF/A-2b and verify determinism + links + outlines.
    let std_1 = engine.render_html(&html).expect("render standard report");
    let std_2 = engine.render_html(&html).expect("second standard report");
    assert_valid_pdf(&std_1, "report standard");
    assert_eq!(std_1, std_2, "report standard PDF must be deterministic");
    assert!(
        find_bytes(&std_1, b"/Subtype /Link") || find_bytes(&std_1, b"/Subtype/Link"),
        "report must emit clickable ToC link annotations"
    );
    assert!(
        find_bytes(&std_1, b"/Outlines"),
        "report must emit PDF bookmark /Outlines"
    );

    let ua_1 = engine
        .render_html_with(&html, &ua_opts)
        .expect("render report PDF/UA-1");
    let ua_2 = engine
        .render_html_with(&html, &ua_opts)
        .expect("second report PDF/UA-1");
    assert_valid_pdf(&ua_1, "report PDF/UA-1");
    assert_eq!(ua_1, ua_2, "report PDF/UA-1 must be deterministic");
    assert_pdf_ua1_markers(&ua_1, "report PDF/UA-1");

    let a2b_opts = RenderOptions {
        pdf_standard: PdfStandard::PdfA2b,
        ..RenderOptions::default()
    };
    let a2b_1 = engine
        .render_html_with(&html, &a2b_opts)
        .expect("render report PDF/A-2b");
    let a2b_2 = engine
        .render_html_with(&html, &a2b_opts)
        .expect("second report PDF/A-2b");
    assert_valid_pdf(&a2b_1, "report PDF/A-2b");
    assert_eq!(a2b_1, a2b_2, "report PDF/A-2b must be deterministic");
    assert_pdf_a_markers(&a2b_1, 2, "report PDF/A-2b");
}

#[test]
fn template_resume_grid_geometry_profiles_and_determinism() {
    let html = load_template("resume.html");
    let engine = Engine::new();

    let ua_opts = RenderOptions {
        pdf_standard: PdfStandard::PdfUa1,
        ..RenderOptions::default()
    };
    let layout = engine
        .layout_html_with(&html, &ua_opts)
        .expect("layout resume template");
    assert!(
        (1..=2).contains(&layout.pages.len()),
        "resume should paginate cleanly in 1-2 pages, got {}",
        layout.pages.len()
    );

    let p1_lines = page_text_lines(&layout.pages[0]);

    // Header flex alignment: name on left, contact details on right.
    let name_line = p1_lines
        .iter()
        .find(|l| l.4.contains("Elena Rostova"))
        .expect("candidate name");
    let contact_line = p1_lines
        .iter()
        .find(|l| l.4.contains("elena.rostova@example.dev"))
        .expect("contact email");
    assert!(
        contact_line.0 > name_line.0 + 180.0,
        "resume contact block (x={}) must sit to the right of candidate name (x={})",
        contact_line.0,
        name_line.0
    );

    // CSS Grid two-column layout: sidebar (Core Stack / ETH Zurich) vs main column (Executive Summary).
    let sidebar_heading = p1_lines
        .iter()
        .find(|l| l.4.contains("CORE STACK") || l.4.contains("Core Stack"))
        .expect("sidebar Core Stack heading");
    let main_heading = p1_lines
        .iter()
        .find(|l| l.4.contains("EXECUTIVE SUMMARY") || l.4.contains("Executive Summary"))
        .expect("main column Executive Summary heading");
    assert!(
        main_heading.0 > sidebar_heading.0 + 155.0,
        "CSS Grid main column (x={}) must sit to the right of 162pt sidebar (x={}) without overlap",
        main_heading.0,
        sidebar_heading.0
    );
    assert!(
        (sidebar_heading.1 - main_heading.1).abs() < 25.0,
        "CSS Grid columns must start aligned at top (sidebar y={}, main y={})",
        sidebar_heading.1,
        main_heading.1
    );

    // Verify PDF/UA structure tree lists & headings.
    let struct_tree = &layout.struct_tree;
    assert!(
        struct_tree
            .nodes
            .iter()
            .any(|n| matches!(n.role, StructRole::List { .. })),
        "resume must emit List structure nodes"
    );
    assert!(
        struct_tree
            .nodes
            .iter()
            .any(|n| matches!(n.role, StructRole::Heading { level: 1, .. })),
        "resume must emit H1 heading node"
    );

    // Verify Standard, PDF/UA-1, and PDF/A-2b outputs & determinism.
    let std_1 = engine.render_html(&html).expect("resume standard");
    let std_2 = engine.render_html(&html).expect("second resume standard");
    assert_valid_pdf(&std_1, "resume standard");
    assert_eq!(std_1, std_2, "resume standard must be deterministic");

    let ua_1 = engine
        .render_html_with(&html, &ua_opts)
        .expect("resume PDF/UA-1");
    let ua_2 = engine
        .render_html_with(&html, &ua_opts)
        .expect("second resume PDF/UA-1");
    assert_valid_pdf(&ua_1, "resume PDF/UA-1");
    assert_eq!(ua_1, ua_2, "resume PDF/UA-1 must be deterministic");
    assert_pdf_ua1_markers(&ua_1, "resume PDF/UA-1");

    let a2b_opts = RenderOptions {
        pdf_standard: PdfStandard::PdfA2b,
        ..RenderOptions::default()
    };
    let a2b_1 = engine
        .render_html_with(&html, &a2b_opts)
        .expect("resume PDF/A-2b");
    let a2b_2 = engine
        .render_html_with(&html, &a2b_opts)
        .expect("second resume PDF/A-2b");
    assert_valid_pdf(&a2b_1, "resume PDF/A-2b");
    assert_eq!(a2b_1, a2b_2, "resume PDF/A-2b must be deterministic");
    assert_pdf_a_markers(&a2b_1, 2, "resume PDF/A-2b");
}

#[test]
#[allow(clippy::too_many_lines)]
fn template_rtl_i18n_bidi_geometry_profiles_and_determinism() {
    let html = load_template("rtl-i18n-document.html");
    let engine = Engine::new();
    let opts = RenderOptions::default();

    // 1. Verify logical CSS box properties resolved to physical right side in RTL.
    let (doc, styles) = engine
        .parse_and_style(&html, &opts)
        .expect("parse and style RTL template");
    let callout_id = doc
        .descendants(doc.root())
        .find(|&id| {
            doc.element(id)
                .is_some_and(|el| el.has_class("notice-callout"))
        })
        .expect("notice-callout element");
    let callout_style = styles.get(callout_id);
    assert_eq!(callout_style.direction, Direction::Rtl);
    assert!(
        (callout_style.margin.right.raw() - 8.0).abs() < 0.01,
        "margin-inline-start must map to physical right in RTL, got {}",
        callout_style.margin.right.raw()
    );
    assert!(
        (callout_style.borders.right.width.raw() - 3.0).abs() < 0.01,
        "border-inline-start must map to physical right border in RTL, got {}",
        callout_style.borders.right.width.raw()
    );

    // 2. Verify RTL layout geometry (flex row, outside list markers, RTL table columns, CJK wrapping).
    let layout = engine
        .layout_html_with(&html, &opts)
        .expect("layout RTL/i18n template");
    assert!(
        !layout.pages.is_empty(),
        "RTL/i18n template must produce at least 1 page"
    );

    let all_lines: Vec<_> = layout.pages.iter().flat_map(page_text_lines).collect();

    // RTL header flex: first child (Arabic title) must be to the RIGHT of second child (REF code).
    let ar_title = all_lines
        .iter()
        .find(|l| l.4.contains("إشعار امتثال تجاري دولي"))
        .expect("Arabic header title");
    let ref_code = all_lines
        .iter()
        .find(|l| l.4.contains("REF-2026-MENA-09"))
        .expect("reference code block");
    assert!(
        ar_title.0 > ref_code.0 + 100.0,
        "RTL flex first child (x={}) must sit to the right of second child (x={})",
        ar_title.0,
        ref_code.0
    );

    // RTL outside list marker must sit to the RIGHT of list item text.
    let bullet_x = all_lines
        .iter()
        .find(|l| l.4.contains('•'))
        .expect("RTL list bullet")
        .0;
    let list_item_x = all_lines
        .iter()
        .find(|l| l.4.contains("دعم كامل للغة العربية"))
        .expect("RTL list item text")
        .0;
    assert!(
        bullet_x > list_item_x,
        "RTL outside list marker (x={bullet_x}) must sit to the right of list item text (x={list_item_x})"
    );

    // RTL table: column 0 ("البند الأول") sits to the RIGHT of column 1 ("LIC-2026-A"),
    // which sits to the RIGHT of column 2 ("$4,800.00").
    let col0_x = all_lines
        .iter()
        .find(|l| l.4.contains("البند الأول"))
        .expect("RTL table col 0")
        .0;
    let col1_x = all_lines
        .iter()
        .find(|l| l.4.contains("LIC-2026-A"))
        .expect("RTL table col 1")
        .0;
    let col2_x = all_lines
        .iter()
        .find(|l| l.4.contains("$4,800.00"))
        .expect("RTL table col 2")
        .0;
    assert!(
        col0_x > col1_x && col1_x > col2_x,
        "RTL table columns must flow right-to-left: col0={col0_x} > col1={col1_x} > col2={col2_x}"
    );

    // CJK paragraph without ASCII spaces inside 300pt container must wrap across >= 2 lines.
    let zh_lines = all_lines
        .iter()
        .filter(|l| {
            l.4.contains("中文")
                || l.4.contains("确认")
                || l.4.contains("换行")
                || l.4.contains("确定性")
        })
        .count();
    assert!(
        zh_lines >= 2,
        "Chinese paragraph without spaces must wrap across >= 2 lines, got {zh_lines}"
    );

    // 3. Emit Standard, PDF/UA-1, and PDF/A-2b and verify /Direction /R2L + determinism.
    let std_1 = engine.render_html(&html).expect("RTL standard PDF");
    let std_2 = engine.render_html(&html).expect("second RTL standard PDF");
    assert_valid_pdf(&std_1, "RTL standard");
    assert_eq!(std_1, std_2, "RTL standard PDF must be deterministic");
    assert!(
        find_bytes(&std_1, b"/Direction /R2L") || find_bytes(&std_1, b"/Direction/R2L"),
        "RTL document must emit /ViewerPreferences /Direction /R2L"
    );

    let ua_opts = RenderOptions {
        pdf_standard: PdfStandard::PdfUa1,
        ..RenderOptions::default()
    };
    let ua_1 = engine
        .render_html_with(&html, &ua_opts)
        .expect("RTL PDF/UA-1");
    let ua_2 = engine
        .render_html_with(&html, &ua_opts)
        .expect("second RTL PDF/UA-1");
    assert_valid_pdf(&ua_1, "RTL PDF/UA-1");
    assert_eq!(ua_1, ua_2, "RTL PDF/UA-1 must be deterministic");
    assert_pdf_ua1_markers(&ua_1, "RTL PDF/UA-1");

    let a2b_opts = RenderOptions {
        pdf_standard: PdfStandard::PdfA2b,
        ..RenderOptions::default()
    };
    let a2b_1 = engine
        .render_html_with(&html, &a2b_opts)
        .expect("RTL PDF/A-2b");
    let a2b_2 = engine
        .render_html_with(&html, &a2b_opts)
        .expect("second RTL PDF/A-2b");
    assert_valid_pdf(&a2b_1, "RTL PDF/A-2b");
    assert_eq!(a2b_1, a2b_2, "RTL PDF/A-2b must be deterministic");
    assert_pdf_a_markers(&a2b_1, 2, "RTL PDF/A-2b");
}

#[test]
fn all_templates_render_deterministically_without_system_fonts_when_bundled_font_registered() {
    // Mirrors the WASM playground environment: system font discovery disabled,
    // fonts registered explicitly in memory.
    let candidate_fonts = [
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
        "/Library/Fonts/Arial.ttf",
        r"C:\Windows\Fonts\arial.ttf",
    ];
    let loaded_fonts: Vec<Vec<u8>> = candidate_fonts
        .iter()
        .filter_map(|p| fs::read(p).ok())
        .collect();
    if loaded_fonts.is_empty() {
        return;
    }

    let engine = Engine::new_without_system_fonts();
    for font_bytes in loaded_fonts {
        engine.register_font(font_bytes);
    }

    for template in [
        "invoice-factur-x.html",
        "multipage-report.html",
        "resume.html",
        "rtl-i18n-document.html",
    ] {
        let html = load_template(template);
        let pdf1 = engine
            .render_html(&html)
            .unwrap_or_else(|e| panic!("system-font-free render failed for {template}: {e}"));
        let pdf2 = engine.render_html(&html).unwrap_or_else(|e| {
            panic!("second system-font-free render failed for {template}: {e}")
        });
        assert_valid_pdf(&pdf1, template);
        assert_eq!(
            pdf1, pdf2,
            "system-font-free render for {template} must be deterministic"
        );
    }
}
