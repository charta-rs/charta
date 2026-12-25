//! WPT-inspired CSS Paged Media & Fragmentation regression suite.
//!
//! Verifies layout semantics and 2x byte-for-byte SHA-256 determinism across:
//! - `@page` pseudo-classes (`:first`, `:left`, `:right`, `:blank`) and named pages
//! - Fragmentation breaks (`break-before`, `break-after`, `break-inside: avoid`)
//! - `orphans` / `widows` line-count guarantees
//! - Repeating table `<thead>` / `<tfoot>` across pages
//! - Floats and `clear`
//! - `position: relative | absolute | fixed` across pages
//! - Table of Contents `target-counter()` and `leader()`
//! - Footnotes (`float: footnote` / `@footnote`)
//! - RTL / `BiDi` mixed-script pagination

use charta_layout::{FragmentKind, LayoutDocument, PageFragment};
use charta_pdf::{Engine, RenderOptions};

// ---------------------------------------------------------------------------
// Minimal pure-Rust SHA-256 (FIPS 180-4) to avoid adding external test deps.
// ---------------------------------------------------------------------------

const SHA256_K: [u32; 64] = [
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

#[allow(clippy::many_single_char_names)]
fn sha256_hex(data: &[u8]) -> String {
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

    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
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
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut hex = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(hex, "{word:08x}");
    }
    hex
}

// ---------------------------------------------------------------------------
// Shared test helpers
// ---------------------------------------------------------------------------

fn render_deterministic_and_layout(label: &str, html: &str) -> (LayoutDocument, Vec<u8>, String) {
    let engine = Engine::new();
    let options = RenderOptions::default();

    let layout = engine
        .layout_html_with(html, &options)
        .unwrap_or_else(|err| panic!("{label}: layout failed: {err}"));
    let pdf_a = engine
        .render_html_with(html, &options)
        .unwrap_or_else(|err| panic!("{label}: render #1 failed: {err}"));
    let pdf_b = engine
        .render_html_with(html, &options)
        .unwrap_or_else(|err| panic!("{label}: render #2 failed: {err}"));

    assert!(pdf_a.starts_with(b"%PDF-1."), "{label}: invalid PDF header");
    assert!(
        pdf_a.ends_with(b"%%EOF") || pdf_a.ends_with(b"%%EOF\n"),
        "{label}: invalid PDF trailer"
    );

    let hash_a = sha256_hex(&pdf_a);
    let hash_b = sha256_hex(&pdf_b);
    assert_eq!(
        hash_a, hash_b,
        "{label}: non-deterministic PDF output (sha256 {hash_a} != {hash_b})"
    );
    assert_eq!(pdf_a, pdf_b, "{label}: PDF byte mismatch across 2 runs");

    (layout, pdf_a, hash_a)
}

fn page_text_lines(page: &PageFragment) -> Vec<(f32, f32, String)> {
    page.fragments
        .iter()
        .filter_map(|frag| match &frag.kind {
            FragmentKind::TextLine { runs, .. } if !runs.is_empty() => {
                let x = frag.rect.x.raw() + runs[0].x_offset.raw();
                let y = frag.rect.y.raw();
                let text: String = runs.iter().map(|r| r.text.as_str()).collect();
                Some((x, y, text))
            }
            _ => None,
        })
        .collect()
}

fn page_contains(page: &PageFragment, needle: &str) -> bool {
    page_text_lines(page)
        .iter()
        .any(|(_, _, text)| text.contains(needle))
}

fn pages_containing(layout: &LayoutDocument, needle: &str) -> Vec<usize> {
    layout
        .pages
        .iter()
        .filter(|p| page_contains(p, needle))
        .map(|p| p.page_number)
        .collect()
}

fn count_lines_containing(page: &PageFragment, needle: &str) -> usize {
    page_text_lines(page)
        .iter()
        .filter(|(_, _, text)| text.contains(needle))
        .count()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn sha256_matches_fips_180_4_test_vectors() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn page_pseudo_first_left_right_blank() {
    let html = r"<!doctype html>
<html><head><style>
  @page { size: 300pt 400pt; margin: 20pt; }
  @page :first { margin-top: 60pt; }
  @page :left { margin-left: 50pt; margin-right: 15pt; }
  @page :right { margin-left: 15pt; margin-right: 50pt; }
  @page :blank { margin: 10pt; }
  .chapter-right { break-before: right; }
</style></head><body>
  <div>Page One Content</div>
  <div class='chapter-right'>Chapter Two Starts Right</div>
</body></html>";

    let (layout, _, _) = render_deterministic_and_layout("page_pseudo", html);
    assert_eq!(
        layout.pages.len(),
        3,
        "expected right(1), blank(2), right(3) pages; got {}",
        layout.pages.len()
    );

    let p1 = &layout.pages[0];
    let p2 = &layout.pages[1];
    let p3 = &layout.pages[2];

    assert!(
        (p1.style.margin.top.raw() - 60.0).abs() < 0.5,
        ":first margin-top"
    );
    assert!(
        (p1.style.margin.right.raw() - 50.0).abs() < 0.5,
        ":right margin-right on p1"
    );
    assert!(p2.is_blank, "page 2 should be marked blank");
    assert!(
        (p2.style.margin.top.raw() - 10.0).abs() < 0.5,
        ":blank margin-top on p2"
    );
    assert!(!p3.is_blank, "page 3 should not be blank");
    assert!(
        (p3.style.margin.left.raw() - 15.0).abs() < 0.5,
        ":right margin-left on p3"
    );
    assert!(page_contains(p1, "Page One Content"));
    assert!(page_contains(p3, "Chapter Two Starts Right"));
}

#[test]
fn page_named_pages_and_orientation() {
    let html = r"<!doctype html>
<html><head><style>
  @page { size: 300pt 400pt; margin: 20pt; }
  @page cover { size: 300pt 400pt; margin: 40pt; }
  @page wide { size: 500pt 300pt; margin: 15pt; }
  .cover { page: cover; }
  .wide { page: wide; }
</style></head><body>
  <section class='cover'><h1>Cover Sheet</h1></section>
  <section class='wide'><p>Wide Landscape Appendix</p></section>
  <section><p>Back To Default Portrait</p></section>
</body></html>";

    let (layout, _, _) = render_deterministic_and_layout("named_pages", html);
    assert_eq!(layout.pages.len(), 3, "expected cover, wide, default pages");

    assert_eq!(layout.pages[0].page_name.as_deref(), Some("cover"));
    assert!((layout.pages[0].style.size.width.raw() - 300.0).abs() < 0.5);

    assert_eq!(layout.pages[1].page_name.as_deref(), Some("wide"));
    assert!(
        layout.pages[1].style.size.width.raw() > layout.pages[1].style.size.height.raw(),
        "named wide page should be landscape"
    );

    assert_eq!(layout.pages[2].page_name.as_deref(), None);
    assert!(
        layout.pages[2].style.size.height.raw() > layout.pages[2].style.size.width.raw(),
        "default page should return to portrait"
    );
}

#[test]
fn break_before_and_break_after_page() {
    let html = r"<!doctype html>
<html><head><style>
  @page { size: 300pt 400pt; margin: 20pt; }
  .after { break-after: page; }
  .before { break-before: page; }
</style></head><body>
  <div class='after'>Section Alpha</div>
  <div>Section Beta</div>
  <div class='before'>Section Gamma</div>
</body></html>";

    let (layout, _, _) = render_deterministic_and_layout("explicit_breaks", html);
    assert_eq!(layout.pages.len(), 3);
    assert_eq!(pages_containing(&layout, "Section Alpha"), vec![1]);
    assert_eq!(pages_containing(&layout, "Section Beta"), vec![2]);
    assert_eq!(pages_containing(&layout, "Section Gamma"), vec![3]);
}

#[test]
fn break_inside_avoid_keeps_card_intact() {
    let html = r"<!doctype html>
<html><head><style>
  @page { size: 300pt 220pt; margin: 20pt; }
  .spacer { height: 110pt; }
  .card { break-inside: avoid; border: 1pt solid #333; padding: 6pt; }
  .card p { margin: 0; line-height: 16pt; }
</style></head><body>
  <div class='spacer'>Lead-in block</div>
  <div class='card'>
    <p>CARD-LINE-1</p>
    <p>CARD-LINE-2</p>
    <p>CARD-LINE-3</p>
    <p>CARD-LINE-4</p>
    <p>CARD-LINE-5</p>
  </div>
</body></html>";

    let (layout, _, _) = render_deterministic_and_layout("break_inside_avoid", html);
    assert!(
        layout.pages.len() >= 2,
        "card should spill cleanly onto page 2"
    );
    let p_first = pages_containing(&layout, "CARD-LINE-1");
    let p_last = pages_containing(&layout, "CARD-LINE-5");
    assert_eq!(p_first, vec![2], "card start should move intact to page 2");
    assert_eq!(
        p_last,
        vec![2],
        "card end should stay on page 2 with card start"
    );
}

#[test]
fn orphans_and_widows_control() {
    // 10-line paragraph placed with limited room so naive split would leave 1-2 lines.
    // With orphans: 3; widows: 3, both pages must hold >= 3 lines (or the whole paragraph moves).
    let html = r"<!doctype html>
<html><head><style>
  @page { size: 300pt 180pt; margin: 20pt; }
  .lead { height: 96pt; }
  p { margin: 0; font-size: 10pt; line-height: 14pt; orphans: 3; widows: 3; }
</style></head><body>
  <div class='lead'>Header</div>
  <p>
    WPTLINE word word word word word word word word
    WPTLINE word word word word word word word word
    WPTLINE word word word word word word word word
    WPTLINE word word word word word word word word
    WPTLINE word word word word word word word word
    WPTLINE word word word word word word word word
    WPTLINE word word word word word word word word
    WPTLINE word word word word word word word word
  </p>
</body></html>";

    let (layout, _, _) = render_deterministic_and_layout("orphans_widows", html);
    assert!(layout.pages.len() >= 2);
    let p1_lines = count_lines_containing(&layout.pages[0], "WPTLINE");
    let p2_lines = count_lines_containing(&layout.pages[1], "WPTLINE");
    assert!(
        p1_lines == 0 || p1_lines >= 3,
        "orphan violation on page 1: only {p1_lines} lines"
    );
    assert!(
        p2_lines == 0 || p2_lines >= 3,
        "widow violation on page 2: only {p2_lines} lines"
    );
}

#[test]
fn repeating_table_thead_and_tfoot() {
    let mut rows = String::new();
    for i in 1..=18 {
        use std::fmt::Write;
        let _ = write!(
            rows,
            "<tr><td>ROW-{i:02}</td><td>Item description {i}</td></tr>"
        );
    }
    let html = format!(
        r"<!doctype html>
<html><head><style>
  @page {{ size: 320pt 220pt; margin: 20pt; }}
  table {{ width: 100%; border-collapse: collapse; font-size: 9pt; }}
  th, td {{ padding: 4pt; border: 0.5pt solid #888; }}
  thead {{ display: table-header-group; }}
  tfoot {{ display: table-footer-group; }}
</style></head><body>
  <table>
    <thead><tr><th>Code</th><th>REPEATED-HEADER</th></tr></thead>
    <tfoot><tr><td colspan='2'>REPEATED-FOOTER</td></tr></tfoot>
    <tbody>{rows}</tbody>
  </table>
</body></html>"
    );

    let (layout, _, _) = render_deterministic_and_layout("repeating_thead_tfoot", &html);
    assert!(
        layout.pages.len() >= 2,
        "expected multi-page table, got {} page(s)",
        layout.pages.len()
    );
    for page in &layout.pages {
        assert!(
            page_contains(page, "REPEATED-HEADER"),
            "page {} missing repeated <thead>",
            page.page_number
        );
        assert!(
            page_contains(page, "REPEATED-FOOTER"),
            "page {} missing repeated <tfoot>",
            page.page_number
        );
    }
}

#[test]
fn floats_and_clear_across_pages() {
    let html = r"<!doctype html>
<html><head><style>
  @page { size: 300pt 260pt; margin: 20pt; }
  .fleft { float: left; width: 90pt; height: 50pt; background: #dde; }
  .fright { float: right; width: 90pt; height: 40pt; background: #edd; }
  .cleared { clear: both; }
</style></head><body>
  <div class='fleft'>LEFT-FLOAT</div>
  <div class='fright'>RIGHT-FLOAT</div>
  <div class='cleared'>CLEARED-BELOW</div>
</body></html>";

    let (layout, _, _) = render_deterministic_and_layout("floats_clear", html);
    assert_eq!(layout.pages.len(), 1);
    let lines = page_text_lines(&layout.pages[0]);

    let left = lines
        .iter()
        .find(|(_, _, t)| t.contains("LEFT-FLOAT"))
        .expect("LEFT-FLOAT line");
    let right = lines
        .iter()
        .find(|(_, _, t)| t.contains("RIGHT-FLOAT"))
        .expect("RIGHT-FLOAT line");
    let cleared = lines
        .iter()
        .find(|(_, _, t)| t.contains("CLEARED-BELOW"))
        .expect("CLEARED-BELOW line");

    assert!(
        right.0 > left.0,
        "right float x ({}) should be greater than left float x ({})",
        right.0,
        left.0
    );
    assert!(
        cleared.1 >= left.1 + 45.0,
        "cleared block y ({}) should be below 50pt left float starting at {}",
        cleared.1,
        left.1
    );
}

#[test]
fn position_relative_absolute_fixed_across_pages() {
    let html = r"<!doctype html>
<html><head><style>
  @page { size: 300pt 240pt; margin: 20pt; }
  .fixed-bar { position: fixed; top: 4pt; left: 20pt; font-size: 8pt; }
  .rel-box { position: relative; top: 10pt; left: 15pt; }
  .abs-host { position: relative; height: 40pt; }
  .abs-child { position: absolute; right: 0; bottom: 0; }
  .p2 { break-before: page; }
</style></head><body>
  <div class='fixed-bar'>FIXED-BANNER</div>
  <div class='rel-box'>REL-OFFSET</div>
  <div class='abs-host'><div class='abs-child'>ABS-CORNER</div></div>
  <div class='p2'>SECOND-PAGE</div>
</body></html>";

    let (layout, _, _) = render_deterministic_and_layout("positioning", html);
    assert_eq!(layout.pages.len(), 2);

    // Fixed element repeats on every page.
    for page in &layout.pages {
        assert!(
            page_contains(page, "FIXED-BANNER"),
            "page {} missing fixed banner",
            page.page_number
        );
    }

    let p1_lines = page_text_lines(&layout.pages[0]);
    let rel = p1_lines
        .iter()
        .find(|(_, _, t)| t.contains("REL-OFFSET"))
        .expect("REL-OFFSET");
    assert!(
        rel.0 >= 34.0,
        "relative left: 15pt should offset from 20pt margin, got x={}",
        rel.0
    );
    assert!(page_contains(&layout.pages[0], "ABS-CORNER"));
}

#[test]
fn toc_target_counter_and_leader() {
    let html = r"<!doctype html>
<html><head><style>
  @page { size: 300pt 260pt; margin: 20pt; }
  a.toc::after { content: leader('.') target-counter(attr(href), page); }
  .ch { break-before: page; }
</style></head><body>
  <h1>Contents</h1>
  <p><a class='toc' href='#ch1'>Chapter One</a></p>
  <p><a class='toc' href='#ch2'>Chapter Two</a></p>
  <h2 id='ch1' class='ch'>Chapter One</h2>
  <p>Alpha body</p>
  <h2 id='ch2' class='ch'>Chapter Two</h2>
  <p>Beta body</p>
</body></html>";

    let (layout, _, _) = render_deterministic_and_layout("toc_target_counter", html);
    assert_eq!(layout.pages.len(), 3);
    assert!(
        !layout.pages[0].links.is_empty(),
        "ToC page should emit internal link annotations"
    );

    let p1_text: String = page_text_lines(&layout.pages[0])
        .into_iter()
        .map(|(_, _, t)| t)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        p1_text.contains('2') && p1_text.contains('3'),
        "ToC target-counter should resolve pages 2 and 3; got:\n{p1_text}"
    );
    assert!(
        p1_text.contains(".."),
        "ToC leader('.') should produce dot leaders; got:\n{p1_text}"
    );
}

#[test]
fn footnotes_placed_at_bottom_of_page() {
    let html = r"<!doctype html>
<html><head><style>
  @page {
    size: 300pt 280pt;
    margin: 20pt;
    @footnote { border-top: 0.5pt solid #444; padding-top: 4pt; }
  }
  .fn { float: footnote; font-size: 8pt; }
</style></head><body>
  <p>Body paragraph with reference.<span class='fn'>FOOTNOTE-TEXT</span></p>
</body></html>";

    let (layout, _, _) = render_deterministic_and_layout("footnotes", html);
    assert_eq!(layout.pages.len(), 1);
    let lines = page_text_lines(&layout.pages[0]);

    let body = lines
        .iter()
        .find(|(_, _, t)| t.contains("Body paragraph"))
        .expect("body line");
    let footnote = lines
        .iter()
        .find(|(_, _, t)| t.contains("FOOTNOTE-TEXT"))
        .expect("footnote line");

    assert!(
        footnote.1 > body.1 + 100.0,
        "footnote y ({}) should be anchored near bottom below body y ({})",
        footnote.1,
        body.1
    );
}

#[test]
fn rtl_bidi_multipage_layout() {
    let html = r"<!doctype html>
<html dir='rtl'><head><style>
  @page { size: 320pt 240pt; margin: 20pt; }
  body { font-size: 11pt; }
  .p2 { break-before: page; }
</style></head><body>
  <h1>عنوان التقرير 2026</h1>
  <p>فقرة باللغة العربية مع نص Latin mixed inline 123.</p>
  <p class='p2'>صفحة ثانية RTL content continues.</p>
</body></html>";

    let (layout, _, _) = render_deterministic_and_layout("rtl_bidi", html);
    assert_eq!(layout.pages.len(), 2);
    assert!(page_contains(&layout.pages[0], "2026"));
    assert!(page_contains(&layout.pages[1], "RTL"));
}
