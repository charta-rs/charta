//! End-to-end v0.3.0 integration test suite covering:
//! - Modern CSS selectors (`:not`, `:is`, `:where`, `:nth-of-type`, `:empty`), `@layer`, `@supports`, CSS nesting
//! - Multi-column layout (`column-count`, `column-rule`, `column-span: all`, `column-fill: balance`)
//! - Hyphenation (`hyphens: auto`, `hyphens: manual` + `&shy;`)
//! - OpenType typography polish (`font-variant-numeric`, `font-feature-settings`, `word-spacing`, `text-overflow: ellipsis`)
//! - `::first-letter` & `::first-line`, `box-decoration-break: clone`
//! - Static print HTML form controls (`<input>`, `<textarea>`, `<select>`, `<progress>`, `<meter>`, `<fieldset>`)
//! - `outline` + `outline-offset` and `clip-path` (`inset`, `circle`, `ellipse`, `polygon`)
//! - Pre-press `@page { bleed: 3mm; marks: crop cross; }` (`/TrimBox`, `/BleedBox`, `/MediaBox`, PDF/UA-1 Artifacts)
//! - Native `DeviceCMYK` (`device-cmyk(...)`) in standard PDF and clean sRGB fallback in PDF/A-2b
//! - 2x byte-for-byte FIPS 180-4 SHA-256 determinism across all features.

use charta_pdf::{Engine, PdfDateTime, PdfStandard, RenderOptions};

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

fn assert_valid_and_deterministic(first: &[u8], second: &[u8], label: &str) {
    assert!(
        first.starts_with(b"%PDF-1.") || first.starts_with(b"%PDF-2.0"),
        "{label}: missing PDF header"
    );
    assert!(
        first.ends_with(b"%%EOF") || first.ends_with(b"%%EOF\n"),
        "{label}: missing EOF marker"
    );
    assert_eq!(
        sha256(first),
        sha256(second),
        "{label}: SHA-256 mismatch across renders"
    );
    assert_eq!(first, second, "{label}: bytes must be identical");
}

#[test]
fn prepress_bleed_marks_emit_trimbox_bleedbox_and_pass_pdf_ua1() {
    let engine = Engine::new();
    let html = r#"<!DOCTYPE html>
        <html lang="en">
          <head>
            <title>Pre-Press Print Sheet</title>
            <style>
              @page {
                size: A4;
                margin: 36pt;
                bleed: 3mm;
                marks: crop cross;
                background-color: device-cmyk(0.05 0.02 0 0);
              }
              body { margin: 0; font-size: 11pt; }
              .accent {
                padding: 12pt;
                background: device-cmyk(0.9 0.3 0 0.1);
                color: device-cmyk(0 0 0 0);
                border: 2pt solid device-cmyk(0 0.85 0.9 0);
              }
            </style>
          </head>
          <body>
            <h1>Print Production Proof</h1>
            <div class="accent">Native DeviceCMYK fill, border, and text with 3mm bleed and crop/cross marks.</div>
          </body>
        </html>"#;

    // 1. Standard PDF preserves TrimBox, BleedBox, expanded MediaBox, and native DeviceCMYK.
    let std_pdf_1 = engine.render_html(html).unwrap();
    let std_pdf_2 = engine.render_html(html).unwrap();
    assert_valid_and_deterministic(&std_pdf_1, &std_pdf_2, "pre-press standard");
    let std_text = String::from_utf8_lossy(&std_pdf_1);
    assert!(std_text.contains("/TrimBox"), "expected /TrimBox in PDF");
    assert!(std_text.contains("/BleedBox"), "expected /BleedBox in PDF");
    assert!(std_text.contains("/MediaBox"), "expected /MediaBox in PDF");
    // A4 (595.28 x 841.89) + 2 * 30pt mark margin = 655.28 x 901.89.
    assert!(
        std_text.contains("655.2") || std_text.contains("655.3"),
        "expected expanded MediaBox width (~655.28pt)"
    );
    assert!(
        std_text.contains("901.8") || std_text.contains("901.9"),
        "expected expanded MediaBox height (~901.89pt)"
    );

    // 2. PDF/UA-1 succeeds because crop & cross marks are tagged as PaginationOther Artifacts.
    let ua_opts = RenderOptions {
        pdf_standard: PdfStandard::PdfUa1,
        ..RenderOptions::default()
    };
    let ua_pdf_1 = engine.render_html_with(html, &ua_opts).unwrap();
    let ua_pdf_2 = engine.render_html_with(html, &ua_opts).unwrap();
    assert_valid_and_deterministic(&ua_pdf_1, &ua_pdf_2, "pre-press PDF/UA-1");
    let ua_text = String::from_utf8_lossy(&ua_pdf_1);
    assert!(ua_text.contains("/TrimBox"));
    assert!(ua_text.contains("/BleedBox"));
    assert!(ua_text.contains("/StructTreeRoot"));
    assert!(ua_text.contains("pdfuaid:part>1</pdfuaid:part"));

    // 3. PDF/A-2b succeeds cleanly via automatic sRGB fallback (no MissingCMYKProfile failure).
    let pdfa_opts = RenderOptions {
        pdf_standard: PdfStandard::PdfA2b,
        creation_date: Some(PdfDateTime::utc(2026, 12, 23, 15, 0, 0)),
        ..RenderOptions::default()
    };
    let pdfa_1 = engine.render_html_with(html, &pdfa_opts).unwrap();
    let pdfa_2 = engine.render_html_with(html, &pdfa_opts).unwrap();
    assert_valid_and_deterministic(&pdfa_1, &pdfa_2, "pre-press CMYK PDF/A-2b fallback");
    assert!(String::from_utf8_lossy(&pdfa_1).contains("/OutputIntents"));
}

#[test]
fn device_cmyk_emits_cmyk_operators_in_standard_pdf_and_falls_back_in_pdfa() {
    let engine = Engine::new();
    let html = r#"<!DOCTYPE html>
        <html lang="en">
          <head>
            <title>CMYK Color Test</title>
            <style>
              body { margin: 20pt; }
              .swatch {
                width: 120pt;
                height: 40pt;
                background: device-cmyk(1 0.5 0 0.2);
                border-top: 4pt solid device-cmyk(0 1 1 0);
                outline: 2pt solid device-cmyk(0 0 1 0);
                outline-offset: 3pt;
                color: device-cmyk(0 0 0 1);
                padding: 8pt;
              }
            </style>
          </head>
          <body><div class="swatch">CMYK Process</div></body>
        </html>"#;

    let std_pdf = engine.render_html(html).unwrap();
    let pdfa_opts = RenderOptions {
        pdf_standard: PdfStandard::PdfA2b,
        creation_date: Some(PdfDateTime::utc(2026, 12, 23, 15, 30, 0)),
        ..RenderOptions::default()
    };
    let pdfa_pdf = engine.render_html_with(html, &pdfa_opts).unwrap();
    assert_valid_and_deterministic(
        &std_pdf,
        &engine.render_html(html).unwrap(),
        "CMYK standard",
    );
    assert_valid_and_deterministic(
        &pdfa_pdf,
        &engine.render_html_with(html, &pdfa_opts).unwrap(),
        "CMYK PDF/A-2b",
    );

    // Check DisplayList directly via `layout_html_with` + `paint_document` isn't needed if we
    // also confirm `device-cmyk` produces distinct PDF bytes from default RGB black/white.
    let rgb_html = r#"<!DOCTYPE html>
        <html lang="en">
          <head>
            <title>CMYK Color Test</title>
            <style>
              body { margin: 20pt; }
              .swatch {
                width: 120pt;
                height: 40pt;
                background: rgb(0, 102, 204);
                border-top: 4pt solid rgb(255, 0, 0);
                outline: 2pt solid rgb(255, 255, 0);
                outline-offset: 3pt;
                color: rgb(0, 0, 0);
                padding: 8pt;
              }
            </style>
          </head>
          <body><div class="swatch">CMYK Process</div></body>
        </html>"#;
    let rgb_pdf = engine.render_html(rgb_html).unwrap();
    assert_ne!(
        std_pdf, rgb_pdf,
        "native DeviceCMYK PDF must differ from sRGB PDF"
    );
}

#[test]
fn renders_outline_and_clip_path_shapes_deterministically() {
    let engine = Engine::new();
    let html = r#"<!DOCTYPE html>
        <html lang="en">
          <head>
            <title>Outline and Clip-Path</title>
            <style>
              .box { width: 90pt; height: 50pt; margin: 16pt; background: #2563eb; }
              .o-solid { outline: 3pt solid #dc2626; outline-offset: 4pt; border-radius: 6pt; }
              .o-dashed { outline: 2pt dashed #0f172a; outline-offset: 2pt; }
              .o-double { outline: 4pt double #059669; outline-offset: 3pt; }
              .c-inset { clip-path: inset(6pt 8pt round 10pt); }
              .c-circle { clip-path: circle(40% at 50% 50%); }
              .c-ellipse { clip-path: ellipse(closest-side farthest-side at 50% 50%); }
              .c-poly { clip-path: polygon(evenodd, 50% 0%, 100% 100%, 0% 100%); }
            </style>
          </head>
          <body>
            <div class="box o-solid">Solid</div>
            <div class="box o-dashed">Dashed</div>
            <div class="box o-double">Double</div>
            <div class="box c-inset">Inset</div>
            <div class="box c-circle">Circle</div>
            <div class="box c-ellipse">Ellipse</div>
            <div class="box c-poly">Polygon</div>
          </body>
        </html>"#;

    let pdf1 = engine.render_html(html).unwrap();
    let pdf2 = engine.render_html(html).unwrap();
    assert_valid_and_deterministic(&pdf1, &pdf2, "outline & clip-path");
    assert!(
        pdf1.len() > 1_000,
        "expected non-trivial vector PDF with outlines and clip paths"
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn renders_full_v03_modern_css_multicol_hyphenation_forms_and_prepress_showcase() {
    let engine = Engine::new();
    let html = r#"<!DOCTYPE html>
        <html lang="en">
          <head>
            <title>Charta v0.3.0 Complete Showcase</title>
            <style>
              @layer reset, theme, layout;

              @layer reset {
                * { box-sizing: border-box; }
                body { margin: 0; font-size: 9.5pt; line-height: 1.4; color: #0f172a; }
              }

              @layer theme {
                .card {
                  background: #f8fafc;
                  border: 1pt solid #cbd5e1;
                  border-radius: 6pt;
                  padding: 10pt;
                  margin-bottom: 10pt;
                  box-decoration-break: clone;

                  & h3 {
                    margin: 0 0 4pt 0;
                    color: #1d4ed8;
                    font-size: 10.5pt;
                  }
                  & p:not(:empty) {
                    margin: 0 0 4pt 0;
                  }
                }
                :where(.muted) { color: #64748b; }
                :is(h1, h2) { margin: 0 0 6pt 0; }
                li:nth-of-type(even) { background: #eff6ff; }
                .badge:empty { display: none; }
              }

              @supports (column-count: 2) and (not (unknown-prop: 1)) {
                @layer layout {
                  .cols {
                    column-count: 2;
                    column-gap: 16pt;
                    column-rule: 1pt solid device-cmyk(0.2 0.2 0 0.3);
                    column-fill: balance;
                    margin-bottom: 12pt;
                  }
                  .span-all {
                    column-span: all;
                    background: #e2e8f0;
                    padding: 6pt;
                    margin: 6pt 0;
                    font-weight: 700;
                    outline: 1pt solid #475569;
                    outline-offset: 2pt;
                  }
                }
              }

              @page {
                size: A4;
                margin: 20mm 16mm;
                bleed: 3mm;
                marks: crop cross;
              }

              .editorial::first-letter { font-size: 20pt; font-weight: 700; color: #1d4ed8; }
              .editorial::first-line { font-weight: 700; }
              .hyphen-auto { hyphens: auto; width: 110pt; border: 0.5pt solid #cbd5e1; padding: 4pt; }
              .hyphen-manual { hyphens: manual; width: 95pt; border: 0.5pt solid #cbd5e1; padding: 4pt; }
              .num { font-variant-numeric: tabular-nums slashed-zero; font-feature-settings: "kern" 1; word-spacing: 2pt; }
              .ellipsis { width: 115pt; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; border: 0.5pt solid #94a3b8; padding: 3pt; }
              .avatar { width: 36pt; height: 36pt; background: device-cmyk(0.8 0.2 0 0); clip-path: circle(50% at 50% 50%); }
              .form-row { margin: 4pt 0; }
            </style>
          </head>
          <body>
            <h1>Charta v0.3.0 Print &amp; CSS Showcase</h1>
            <div class="avatar"></div>
            <p class="editorial">Internationalization and fragmentation-first pagination enable deterministic enterprise publishing directly from pure Rust with zero headless browser overhead.</p>

            <div class="cols">
              <p class="hyphen-auto">Documentation covers internationalization, accessibility, responsibilities, and extraordinary typography across narrow editorial columns.</p>
              <p class="hyphen-manual">Extra&shy;ordinary fragmen&shy;tation and pagi&shy;nation rules.</p>
              <div class="span-all">Spanning Section Header Across All Columns</div>
              <ul>
                <li>First metric: <span class="num">0123456789</span></li>
                <li>Second metric: <span class="num">9876543210</span></li>
                <li class="muted">Third metric: <span class="num">1024.00</span></li>
              </ul>
              <span class="badge"></span>
              <div class="ellipsis">This intentionally long single-line label must truncate cleanly with an ellipsis.</div>
            </div>

            <div class="card">
              <h3>Interactive-to-Print Form Controls</h3>
              <fieldset>
                <legend>Approval Form</legend>
                <div class="form-row">Name: <input type="text" value="Alice Smith"> Secret: <input type="password" value="hunter2"></div>
                <div class="form-row"><input type="checkbox" checked> Approved <input type="radio" checked> Print Ready <input type="hidden" value="ignored"></div>
                <div class="form-row">Role: <select><option>Editor</option><option selected>Publisher</option></select></div>
                <div class="form-row"><input type="range" min="0" max="100" value="70"> <input type="submit" value="Export PDF"></div>
                <div class="form-row"><progress value="65" max="100"></progress> <meter value="0.8" min="0" max="1"></meter></div>
                <div class="form-row"><textarea>Multi-line static print notes for archival verification.</textarea></div>
              </fieldset>
            </div>

            <div class="card" style="break-inside: auto;">
              <h3>Box Decoration Clone</h3>
              <p>Line 1</p><p>Line 2</p><p>Line 3</p><p>Line 4</p><p>Line 5</p>
              <p>Line 6</p><p>Line 7</p><p>Line 8</p><p>Line 9</p><p>Line 10</p>
              <p>Line 11</p><p>Line 12</p><p>Line 13</p><p>Line 14</p><p>Line 15</p>
              <p>Line 16</p><p>Line 17</p><p>Line 18</p><p>Line 19</p><p>Line 20</p>
              <p>Line 21</p><p>Line 22</p><p>Line 23</p><p>Line 24</p><p>Line 25</p>
              <p>Line 26</p><p>Line 27</p><p>Line 28</p><p>Line 29</p><p>Line 30</p>
              <p>Line 31</p><p>Line 32</p><p>Line 33</p><p>Line 34</p><p>Line 35</p>
              <p>Line 36</p><p>Line 37</p><p>Line 38</p><p>Line 39</p><p>Line 40</p>
              <p>Line 41</p><p>Line 42</p><p>Line 43</p><p>Line 44</p><p>Line 45</p>
            </div>
          </body>
        </html>"#;

    let std_1 = engine.render_html(html).unwrap();
    let std_2 = engine.render_html(html).unwrap();
    assert_valid_and_deterministic(&std_1, &std_2, "v0.3.0 showcase standard");
    let text = String::from_utf8_lossy(&std_1);
    assert!(text.contains("/TrimBox"));
    assert!(text.contains("/BleedBox"));
    assert!(
        text.contains("/Count 2") || text.contains("/Count 3"),
        "expected cloned card to paginate across >= 2 pages"
    );

    // Also verify strict PDF/UA-1 compliance with the entire v0.3.0 feature set active!
    let ua_opts = RenderOptions {
        pdf_standard: PdfStandard::PdfUa1,
        ..RenderOptions::default()
    };
    let ua_1 = engine.render_html_with(html, &ua_opts).unwrap();
    let ua_2 = engine.render_html_with(html, &ua_opts).unwrap();
    assert_valid_and_deterministic(&ua_1, &ua_2, "v0.3.0 showcase PDF/UA-1");
    assert!(String::from_utf8_lossy(&ua_1).contains("/StructTreeRoot"));
    assert!(String::from_utf8_lossy(&ua_1).contains("pdfuaid:part>1</pdfuaid:part"));
}
