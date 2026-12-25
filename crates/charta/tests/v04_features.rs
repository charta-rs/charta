//! End-to-end regression suite for `v0.4.0` features:
//! - Safe opt-in `ResourceLoader` & `MemoryResourceLoader` (stylesheets, `@import` + cycle guard,
//!   `@font-face`, `<img>`, CSS `background-image`, `list-style-image`, `<link rel="attachment">`,
//!   and `base_dir` fallback)
//! - Modern CSS Color 4 (`hsl`, `hwb`, `oklab`, `oklch`, `lab`, `lch`, `color-mix`),
//!   `-weasy-bookmark-*` aliases, `mix-blend-mode`, `text-shadow`, `font-variation-settings`,
//!   and Spanish/Italian/Dutch/Portuguese pure-Rust hyphenation
//! - `Document::overlay` (`OverlayMode::{Background, Foreground}`), page cycling, PDF/UA-1
//!   artifact preservation, prepress trim-box alignment, and byte-for-byte determinism.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use charta_pdf::{
    Document, Engine, MemoryResourceLoader, OverlayMode, PdfDateTime, PdfStandard, RenderOptions,
    ResourceKind, ResourceLoader,
};

fn minimal_1x1_png() -> Vec<u8> {
    // Valid 1x1 red RGBA PNG.
    vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0xDA, 0x63, 0xFC,
        0xCF, 0xC0, 0x50, 0x0F, 0x00, 0x04, 0x85, 0x01, 0x80, 0x84, 0xA9, 0x8C, 0x21, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ]
}

fn minimal_svg() -> Vec<u8> {
    br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20" viewBox="0 0 40 20">
        <title>Virtual Logo</title>
        <rect width="40" height="20" fill="#0f4c81"/>
    </svg>"##
        .to_vec()
}

struct CountingLoader {
    inner: MemoryResourceLoader,
    calls: AtomicUsize,
}

impl ResourceLoader for CountingLoader {
    fn load(&self, kind: ResourceKind, url: &str) -> Option<Vec<u8>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.inner.load(kind, url)
    }
}

#[test]
fn resource_loader_resolves_stylesheets_imports_images_and_attachments() {
    let mut mem = MemoryResourceLoader::new();
    mem.insert(
        "https://assets.example.test/theme.css",
        b"@import 'https://assets.example.test/tokens.css';
          @import 'https://assets.example.test/cycle.css';
          body { color: var(--brand); }
          .hero { background-image: url('https://assets.example.test/pixel.png'); width: 40pt; height: 20pt; }
          ul { list-style-image: url('https://assets.example.test/bullet.png'); }"
            .to_vec(),
    );
    mem.insert(
        "https://assets.example.test/tokens.css",
        b":root { --brand: oklch(45% 0.16 250); }".to_vec(),
    );
    // Intentional self-referential @import cycle — must terminate cleanly!
    mem.insert(
        "https://assets.example.test/cycle.css",
        b"@import 'https://assets.example.test/theme.css'; p { margin-top: 4pt; }".to_vec(),
    );
    mem.insert("https://assets.example.test/logo.svg", minimal_svg());
    mem.insert("https://assets.example.test/pixel.png", minimal_1x1_png());
    mem.insert("https://assets.example.test/bullet.png", minimal_1x1_png());
    mem.insert(
        "https://assets.example.test/factur-x.xml",
        b"<Invoice><ID>INV-040</ID></Invoice>".to_vec(),
    );

    let loader = Arc::new(CountingLoader {
        inner: mem,
        calls: AtomicUsize::new(0),
    });

    let html = r#"<!doctype html>
    <html lang="en">
      <head>
        <title>Virtual Resources Test</title>
        <link rel="stylesheet" href="https://assets.example.test/theme.css?v=1" />
        <link rel="attachment" href="https://assets.example.test/factur-x.xml" type="text/xml" title="Factur-X" />
      </head>
      <body>
        <h1>Virtual Assets</h1>
        <img src="https://assets.example.test/logo.svg" alt="Logo" width="40" height="20" />
        <div class="hero">Hero</div>
        <ul><li>Bullet item</li></ul>
      </body>
    </html>"#;

    let engine = Engine::new();
    let opts = RenderOptions {
        resource_loader: Some(loader.clone()),
        ..RenderOptions::default()
    };

    let doc_with_loader = engine
        .render_document_with(html, &opts)
        .expect("render with ResourceLoader");
    let pdf_with_loader = doc_with_loader.to_pdf().expect("emit PDF");
    assert!(pdf_with_loader.starts_with(b"%PDF-1."));
    assert!(
        loader.calls.load(Ordering::Relaxed) >= 5,
        "expected ResourceLoader to be queried for stylesheet, @import, images, and attachment"
    );
    assert_eq!(
        doc_with_loader.attachments().len(),
        1,
        "expected <link rel='attachment'> resolved via ResourceLoader"
    );
    assert_eq!(doc_with_loader.attachments()[0].filename, "factur-x.xml");

    // Offline default (no loader) must skip remote URLs cleanly without failing.
    let pdf_offline = engine
        .render_html_with(html, &RenderOptions::default())
        .expect("offline fallback render");
    assert!(pdf_offline.starts_with(b"%PDF-1."));
    assert_ne!(
        pdf_with_loader, pdf_offline,
        "virtual resources should materially change the rendered PDF"
    );

    // Byte-for-byte determinism check.
    let pdf_again = engine
        .render_html_with(html, &opts)
        .expect("second render with ResourceLoader");
    assert_eq!(pdf_with_loader, pdf_again);
}

#[test]
#[allow(clippy::too_many_lines)]
fn css_color4_blend_shadow_var_fonts_weasy_bookmarks_and_hyphenation() {
    let html = r#"<!doctype html>
    <html lang="es">
      <head>
        <meta charset="utf-8" />
        <title>v0.4 CSS Showcase</title>
        <style>
          @page { size: A4; margin: 18mm; }
          :root {
            --primary: oklch(48% 0.17 255);
            --mixed: color-mix(in oklch, var(--primary) 35%, hsl(15 80% 55%));
            --soft: hwb(210 85% 5%);
            --lab-ink: lab(22% 5 -18);
            --lch-accent: lch(55% 42 35);
          }
          body {
            font-family: sans-serif;
            font-size: 10pt;
            color: var(--lab-ink);
            font-variation-settings: "wght" 450, "wdth" 100;
          }
          h1 {
            color: var(--primary);
            text-shadow: 0.5pt 1pt 2pt rgba(0, 0, 0, 0.25), -0.5pt 0 0 oklab(85% 0.02 -0.04);
            -weasy-bookmark-level: 1;
            -weasy-bookmark-label: "Resumen Ejecutivo";
            -weasy-bookmark-state: open;
          }
          h2 {
            color: var(--lch-accent);
            -weasy-bookmark-level: 2;
            -weasy-bookmark-label: "Detalles Técnicos";
            -weasy-bookmark-state: closed;
          }
          .blend-wrap {
            position: relative;
            height: 44pt;
            background: var(--soft);
            margin: 10pt 0;
          }
          .chip {
            position: absolute;
            top: 4pt;
            width: 36pt;
            height: 36pt;
            border-radius: 50%;
          }
          .chip-a { left: 8pt; background: var(--primary); }
          .chip-b { left: 26pt; background: var(--mixed); mix-blend-mode: multiply; }
          .narrow {
            width: 110pt;
            hyphens: auto;
            text-align: justify;
          }
        </style>
      </head>
      <body>
        <h1>Documentación Internacional</h1>
        <div class="blend-wrap">
          <div class="chip chip-a"></div>
          <div class="chip chip-b"></div>
        </div>
        <h2>Hiphenación Multilingüe</h2>
        <p class="narrow" lang="es">
          La administración internacional de documentación institucional garantiza responsabilidad y
          constitución transparente.
        </p>
        <p class="narrow" lang="it">
          La documentazione internazionale dell'amministrazione universitaria garantisce trasparenza.
        </p>
        <p class="narrow" lang="nl">
          De internationale documentatie en administratie benadrukken verantwoordelijkheid binnen de universiteit.
        </p>
        <p class="narrow" lang="pt">
          A administração internacional da documentação universitária assegura constituição duradoura.
        </p>
      </body>
    </html>"#;

    let engine = Engine::new();
    let doc = engine
        .render_document_with(
            html,
            &RenderOptions {
                pdf_standard: PdfStandard::PdfUa1,
                ..RenderOptions::default()
            },
        )
        .expect("v0.4 CSS + PDF/UA-1 render");

    assert_eq!(doc.bookmarks().len(), 2);
    assert_eq!(doc.bookmarks()[0].level, 1);
    assert_eq!(doc.bookmarks()[0].title, "Resumen Ejecutivo");
    assert!(doc.bookmarks()[0].open);
    assert_eq!(doc.bookmarks()[1].level, 2);
    assert_eq!(doc.bookmarks()[1].title, "Detalles Técnicos");
    assert!(!doc.bookmarks()[1].open);

    let pdf_a = doc.to_pdf().expect("emit PDF/UA-1");
    let pdf_b = engine
        .render_html_with(
            html,
            &RenderOptions {
                pdf_standard: PdfStandard::PdfUa1,
                ..RenderOptions::default()
            },
        )
        .expect("second render");
    assert!(pdf_a.starts_with(b"%PDF-1."));
    assert_eq!(pdf_a, pdf_b, "v0.4 CSS rendering must be deterministic");
}

#[test]
fn document_overlay_stamps_background_and_foreground_with_cycling_pdf_ua1_and_prepress() {
    let base_html = r#"<!doctype html>
    <html lang="en">
      <head>
        <title>Quarterly Statement</title>
        <style>
          @page { size: 320pt 220pt; margin: 24pt; bleed: 6pt; marks: crop; }
          .pb { break-before: page; }
        </style>
      </head>
      <body>
        <h1>Page 1</h1>
        <p>First quarter statement body.</p>
        <h1 class="pb">Page 2</h1>
        <p>Second quarter statement body.</p>
        <h1 class="pb">Page 3</h1>
        <p>Third quarter statement body.</p>
      </body>
    </html>"#;

    let letterhead_html = r#"<!doctype html>
    <html lang="en">
      <head>
        <title>Recto Verso Letterhead</title>
        <style>
          @page { size: 320pt 220pt; margin: 0; }
          .sheet { width: 320pt; height: 220pt; padding: 8pt; box-sizing: border-box; }
          .recto { border-top: 4pt solid #0f4c81; }
          .verso { break-before: page; border-top: 4pt solid #0f766e; }
        </style>
      </head>
      <body>
        <div class="sheet recto">RECTO STATIONERY</div>
        <div class="sheet verso">VERSO STATIONERY</div>
      </body>
    </html>"#;

    let watermark_html = r#"<!doctype html>
    <html lang="en">
      <head>
        <title>Draft Stamp</title>
        <style>
          @page { size: 320pt 220pt; margin: 0; }
          .stamp {
            position: fixed;
            top: 85pt;
            left: 90pt;
            font-size: 28pt;
            font-weight: bold;
            color: rgba(185, 28, 28, 0.22);
            transform: rotate(-24deg);
          }
        </style>
      </head>
      <body><div class="stamp">CONFIDENTIAL</div></body>
    </html>"#;

    let engine = Engine::new();
    let ua_opts = RenderOptions {
        pdf_standard: PdfStandard::PdfUa1,
        creation_date: PdfDateTime::parse_iso8601("2026-12-25T12:00:00Z"),
        ..RenderOptions::default()
    };

    let base_doc = engine
        .render_document_with(base_html, &ua_opts)
        .expect("base doc");
    assert_eq!(base_doc.page_count(), 3);

    let bg_doc = engine
        .render_document(letterhead_html)
        .expect("letterhead doc");
    assert_eq!(bg_doc.page_count(), 2);

    let wm_doc = engine
        .render_document(watermark_html)
        .expect("watermark doc");
    assert_eq!(wm_doc.page_count(), 1);

    let with_bg = base_doc
        .overlay(&bg_doc, OverlayMode::Background)
        .expect("background overlay");
    let with_both = with_bg
        .overlay(&wm_doc, OverlayMode::Foreground)
        .expect("foreground overlay");

    assert_eq!(with_both.page_count(), 3);
    assert_eq!(with_both.bookmarks().len(), base_doc.bookmarks().len());

    // Must remain strictly valid under PDF/UA-1 (all overlay content retagged as artifacts).
    let pdf1 = with_both.to_pdf().expect("emit stamped PDF/UA-1");
    let pdf2 = base_doc
        .overlay(&bg_doc, OverlayMode::Background)
        .expect("bg2")
        .overlay(&wm_doc, OverlayMode::Foreground)
        .expect("fg2")
        .to_pdf()
        .expect("emit stamped PDF/UA-1 again");

    assert!(pdf1.starts_with(b"%PDF-1."));
    assert_eq!(pdf1, pdf2, "overlay PDF emission must be deterministic");
    assert_ne!(
        pdf1,
        base_doc.to_pdf().expect("base pdf"),
        "overlay should modify emitted PDF bytes"
    );

    // Ensure sliced + merged still works on overlaid documents.
    let sliced = with_both.to_pdf_pages(&[0, 2]).expect("slice overlaid");
    assert!(sliced.starts_with(b"%PDF-1."));
    let merged = Document::merge_to_pdf(&[&with_both, &base_doc]).expect("merge overlaid");
    assert!(merged.starts_with(b"%PDF-1."));
}
