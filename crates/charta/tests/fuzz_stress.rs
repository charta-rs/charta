//! Deterministic fuzzing, property-based stress testing, and adversarial hardening suite.
//!
//! Runs directly under `cargo test --offline` on stable toolchains without requiring
//! nightly `cargo-fuzz`, verifying:
//! - zero panics on malformed/adversarial HTML, CSS, `@page`, tables, flex/grid, and media
//! - strict `max_dom_nodes` and `max_pages` resource budget enforcement
//! - byte-for-byte PDF determinism across Rayon parallel execution and `Engine::render_batch`.

use std::fmt::Write as _;

use charta_css::{parse_inline_declarations, parse_stylesheet};
use charta_dom::Document;
use charta_pdf::{Engine, RenderOptions, ResourceLimits};

/// Fast, deterministic `XorShift64*` PRNG for reproducible fuzz test cases.
struct Rng(u64);

impl Rng {
    const fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn range(&mut self, upper: usize) -> usize {
        if upper == 0 {
            return 0;
        }
        (self.next_u64() as usize) % upper
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.range(items.len())]
    }
}

fn fuzz_limits() -> RenderOptions {
    RenderOptions {
        limits: ResourceLimits {
            max_dom_nodes: 2_500,
            max_pages: 12,
            ..ResourceLimits::default()
        },
        ..RenderOptions::default()
    }
}

fn assert_valid_pdf_bytes(pdf: &[u8], label: &str) {
    assert!(pdf.starts_with(b"%PDF-1."), "{label}: invalid PDF header");
    assert!(
        pdf.ends_with(b"%%EOF") || pdf.ends_with(b"%%EOF\n"),
        "{label}: invalid PDF EOF"
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn adversarial_html_css_tables_paged_media_never_panic() {
    let engine = Engine::new();
    let opts = fuzz_limits();

    let adversarial_cases: &[(&str, &str)] = &[
        ("empty", ""),
        ("whitespace_only", "   \n\t\r\n  "),
        ("null_and_control_bytes", "<p>a\0b\x01\x07\x1b[31mhi</p>"),
        (
            "unicode_rtl_emoji_combining",
            "<p>مرحبا بالعالم 🌍👨‍👩‍👧‍👦 e\u{0301}\u{200b}\u{feff} 日本語テスト</p>",
        ),
        (
            "unclosed_tags_foster_parenting",
            "<table><div><tr><td>A<td>B<table><tr><td>C</div>",
        ),
        (
            "zero_and_huge_page_dimensions",
            "<style>@page { size: 0pt 0pt; margin: 9999pt; }</style><p>Tiny page</p>",
        ),
        (
            "negative_margins_and_huge_font",
            "<style>body { margin: -500pt; font-size: 9999pt; line-height: 0.001; letter-spacing: -999pt; }</style><p>Big</p>",
        ),
        (
            "zero_font_size_and_border_radius",
            "<style>div { font-size: 0pt; border: 0pt solid red; border-radius: 999999pt; padding: -20pt; width: 0pt; height: 0pt; }</style><div>Hidden?</div>",
        ),
        (
            "pathological_colspan_rowspan",
            r#"<table style="border-collapse: collapse; width: 100%">
                <colgroup><col span="999999" style="width: 1pt"></colgroup>
                <tr><td colspan="999999" rowspan="999999">Giant</td><td rowspan="0">Zero</td></tr>
                <tr><td colspan="0" rowspan="-5">Neg</td></tr>
              </table>"#,
        ),
        (
            "table_fixed_zero_width_and_empty",
            r#"<table style="table-layout: fixed; width: 0pt; border-spacing: 9999pt"><thead><tr></tr></thead><tbody></tbody><tfoot><tr><td></td></tr></tfoot></table>"#,
        ),
        (
            "pathological_grid_repeat",
            r#"<style>.g { display: grid; grid-template-columns: repeat(999999, 1fr); gap: -10pt; }</style><div class="g"><div>A</div><div>B</div></div>"#,
        ),
        (
            "pathological_flex_extreme_values",
            r#"<style>.f { display: flex; flex-wrap: wrap; gap: 9999pt; } .i { flex: 99999 0 0%; min-width: 9999pt; max-width: 1pt; }</style><div class="f"><div class="i">X</div><div class="i">Y</div></div>"#,
        ),
        (
            "paged_media_blank_and_extreme_counters",
            r#"<style>
                @page { @top-left { content: counter(page, lower-roman) " " string(missing, first-except) element(nope); } }
                @page :blank { @center { content: "BLANK"; } }
                h1 { counter-reset: page -2147483648; break-before: right; break-after: left; bookmark-level: 255; }
              </style><h1>One</h1><h1>Two</h1><h1>Three</h1>"#,
        ),
        (
            "corrupt_media_data_uris_and_svg",
            r#"<img src="data:image/png;base64,NOT_VALID_BASE64!!!" width="0" height="0" />
               <img src="data:image/jpeg;base64,/9j/corrupt" style="object-fit: cover; width: 100pt; height: 0pt" />
               <img src="file:///C:/Windows/System32/drivers/etc/hosts" />
               <img src="../../../etc/passwd" />
               <svg width="0" height="0" viewBox="0 0 0 0"><rect width="-10" height="NaN"/></svg>
               <svg><unclosed><path d="M 0 0 L NaN Inf"/></svg>"#,
        ),
        (
            "broken_links_and_duplicate_anchors",
            r##"<a href="#missing">Broken</a><a href="">Empty</a><a href="javascript:alert(1)">JS</a>
                <h1 id="dup">A</h1><h2 id="dup">B</h2><a href="#dup">Jump</a>"##,
        ),
        (
            "malformed_css_recovery",
            r"<style>
                @media print { @page :first :left :unknown { size: ; margin: a b c d e; @top-left { content: attr(); } } }
                div:nth-child(999999999n-999999999) { color: #zzzzzz; width: calc(100% / 0); }
                {{{{{{}}}}}} /* unclosed comment
              </style><p>Still renders</p>",
        ),
    ];

    for (name, html) in adversarial_cases {
        let res1 = engine.render_html_with(html, &opts);
        let res2 = engine.render_html_with(html, &opts);
        match (res1, res2) {
            (Ok(pdf1), Ok(pdf2)) => {
                assert_valid_pdf_bytes(&pdf1, name);
                assert_eq!(
                    pdf1, pdf2,
                    "adversarial case '{name}' must be deterministic"
                );
            }
            (Err(_), Err(_)) => {
                // Clean error (e.g. InvalidPageDimensions or PageBudgetExceeded) is valid!
            }
            (a, b) => panic!(
                "adversarial case '{name}' produced inconsistent Ok/Err: {:?} vs {:?}",
                a.is_ok(),
                b.is_ok()
            ),
        }
    }
}

#[test]
fn deeply_nested_dom_respects_budget_without_stack_overflow() {
    let engine = Engine::new();

    // Moderate nesting (40 levels) renders cleanly without stack issues.
    let mut ok_html = String::new();
    for _ in 0..40 {
        ok_html.push_str("<div style='padding:0.5pt'>");
    }
    ok_html.push_str("<p>Deep leaf</p>");
    for _ in 0..40 {
        ok_html.push_str("</div>");
    }
    let pdf = engine.render_html_with(&ok_html, &fuzz_limits()).unwrap();
    assert_valid_pdf_bytes(&pdf, "40-deep nested divs");

    // Adversarial nesting (300 levels) must fail cleanly with NestingDepthExceeded, NEVER stack overflow.
    let mut deep_html = String::new();
    for _ in 0..300 {
        deep_html.push_str("<div>");
    }
    deep_html.push_str("<p>Too deep</p>");
    for _ in 0..300 {
        deep_html.push_str("</div>");
    }
    let err = engine
        .render_html_with(&deep_html, &fuzz_limits())
        .unwrap_err();
    assert!(
        err.to_string().contains("nesting depth exceeded"),
        "expected nesting depth error, got: {err}"
    );

    // 2,000 paragraphs must trip `max_dom_nodes = 500` cleanly.
    let mut wide_html = String::new();
    for i in 0..2_000 {
        let _ = write!(wide_html, "<p>Item {i}</p>");
    }
    let tight = RenderOptions {
        limits: ResourceLimits {
            max_dom_nodes: 500,
            max_pages: 10,
            ..ResourceLimits::default()
        },
        ..RenderOptions::default()
    };
    assert!(engine.render_html_with(&wide_html, &tight).is_err());
}

#[test]
fn fuzz_css_parser_random_and_mutated_inputs() {
    let mut rng = Rng::new(0xC4A7_7A01_5EED_CAFE);
    let tokens = [
        "@page",
        ":first",
        ":left",
        ":right",
        ":blank",
        "@top-left",
        "@bottom-center",
        "@media print",
        "@media screen",
        "{",
        "}",
        ";",
        ":",
        ",",
        "(",
        ")",
        "[",
        "]",
        "size:",
        "margin:",
        "padding:",
        "border:",
        "border-radius:",
        "display:",
        "flex",
        "grid",
        "table",
        "none",
        "auto",
        "100%",
        "12pt",
        "-5px",
        "0",
        "999999em",
        "1fr",
        "repeat(100, 1fr)",
        "minmax(0, 1fr)",
        "counter(page)",
        "counter(pages, upper-roman)",
        "string(ch, first-except)",
        "element(hdr)",
        "running(hdr)",
        "content:",
        "\"abc\"",
        "attr(title)",
        "nth-child(2n+1)",
        "nth-child(even)",
        "!important",
        "#ff00aa",
        "rgb(1,2,3)",
        "rgba(0,0,0,0.5)",
        "break-before:",
        "left",
        "right",
        "always",
        "avoid",
        "bookmark-level:",
        "/*",
        "*/",
        "\\",
        "\0",
        "\n",
    ];

    for _ in 0..600 {
        let count = 1 + rng.range(40);
        let mut css = String::with_capacity(count * 8);
        for _ in 0..count {
            css.push_str(rng.pick(&tokens));
            if rng.range(3) != 0 {
                css.push(' ');
            }
        }
        let _ = parse_stylesheet(&css);
        let _ = parse_inline_declarations(&css);
    }

    // Also test arbitrary printable+UTF-8 byte fuzzing on DOM & CSS parsers.
    let alphabet: Vec<char> = "<>/'\"=&;:{}()[]@#.*+~-0123456789abcdef\n\t\0日本語🔥"
        .chars()
        .collect();
    for _ in 0..400 {
        let len = rng.range(180);
        let mut s = String::with_capacity(len);
        for _ in 0..len {
            s.push(*rng.pick(&alphabet));
        }
        let _ = parse_stylesheet(&s);
        let _ = Document::parse_html_with_max_nodes(&s, 500);
    }
}

#[test]
fn fuzz_grammar_generated_html_documents_end_to_end() {
    let engine = Engine::new();
    let opts = fuzz_limits();
    let mut rng = Rng::new(0xDEAD_BEEF_4242_1337);

    let css_snippets = [
        "@page { size: A4; margin: 15mm; @bottom-center { content: \"P\" counter(page) \"/\" counter(pages); } }",
        "@page :first { margin: 10mm; @top-right { content: none; } }",
        "@page wide { size: A4 landscape; margin: 12mm; }",
        "body { font-size: 9pt; line-height: 1.3; }",
        "table { width: 100%; border-collapse: collapse; }",
        "table { width: 80%; border-collapse: separate; border-spacing: 3pt; margin: auto; }",
        "td, th { border: 1pt solid #94a3b8; padding: 3pt; }",
        "tr:nth-child(even) { background: #f1f5f9; }",
        ".flex { display: flex; flex-wrap: wrap; gap: 6pt; }",
        ".grid { display: grid; grid-template-columns: repeat(3, 1fr); gap: 4pt; }",
        ".card { border: 1pt dashed #2563eb; border-radius: 6pt; padding: 4pt; break-inside: avoid; }",
        ".wide { page: wide; }",
        ".hdr { position: running(h); font-size: 8pt; }",
        "h2 { string-set: sec content(text); break-after: avoid; }",
        "p { orphans: 2; widows: 2; }",
    ];

    let body_blocks = [
        "<div class='hdr'>Running Header</div>",
        "<h2 id='s1'>Section Heading</h2>",
        "<p>Lorem ipsum dolor sit amet, consectetur adipiscing elit. <a href='#s1'>Back</a> and <a href='https://example.com'>Link</a>.</p>",
        "<div class='flex'><div class='card'>Flex A</div><div class='card'>Flex B</div><div class='card'>Flex C</div></div>",
        "<div class='grid'><div class='card'>G1</div><div class='card'>G2</div><div class='card'>G3</div><div class='card'>G4</div></div>",
        "<table><thead><tr><th>K</th><th>V</th></tr></thead><tbody><tr><td rowspan='2'>R1</td><td>100</td></tr><tr><td>200</td></tr><tr><td colspan='2'>Total: 300</td></tr></tbody><tfoot><tr><td>End</td><td>OK</td></tr></tfoot></table>",
        "<div class='wide'><p>Landscape section paragraph with <strong>bold</strong> and <em>italic</em> text.</p></div>",
        "<svg width='80' height='30' viewBox='0 0 80 30' xmlns='http://www.w3.org/2000/svg'><rect width='80' height='30' fill='#0ea5e9' rx='4'/></svg>",
        "<ul><li>Alpha</li><li>Beta</li><li>Gamma</li></ul>",
        "<hr/>",
    ];

    // Generate 80 randomized multi-feature documents and render in parallel batch + verify determinism.
    let mut docs = Vec::with_capacity(80);
    for case_idx in 0..80 {
        let mut html = String::from("<!DOCTYPE html><html><head><style>");
        let n_css = 1 + rng.range(6);
        for _ in 0..n_css {
            html.push_str(rng.pick(&css_snippets));
            html.push('\n');
        }
        html.push_str("</style></head><body>");
        let n_blocks = 1 + rng.range(10);
        for _ in 0..n_blocks {
            html.push_str(rng.pick(&body_blocks));
        }
        let _ = write!(html, "<p>Case #{case_idx}</p></body></html>");
        docs.push(html);
    }

    let batch1 = engine.render_batch(&docs, &opts);
    let batch2 = engine.render_batch(&docs, &opts);
    assert_eq!(batch1.len(), docs.len());

    for (idx, (r1, r2)) in batch1.into_iter().zip(batch2).enumerate() {
        let pdf1 = r1.unwrap_or_else(|e| panic!("generated doc #{idx} failed: {e}"));
        let pdf2 = r2.unwrap_or_else(|e| panic!("generated doc #{idx} failed on 2nd run: {e}"));
        assert_valid_pdf_bytes(&pdf1, &format!("fuzz doc #{idx}"));
        assert_eq!(
            pdf1, pdf2,
            "fuzz doc #{idx} must be byte-for-byte deterministic across Rayon batch"
        );
    }
}

#[test]
fn adversarial_calc_vars_and_font_face_never_panic_or_hang() {
    let engine = Engine::new();
    let opts = fuzz_limits();

    // 1. Deeply nested `calc(...)` beyond MAX_CALC_DEPTH, divide-by-zero, invalid units.
    let deep_calc = format!("{}10pt{}", "calc(".repeat(80), ")".repeat(80));
    // 2. Billion-laughs CSS variable expansion + cyclic variables.
    let mut bomb_vars = String::from(":root { --v0: 1pt 1pt 1pt 1pt;");
    for i in 1..=25 {
        let _ = write!(bomb_vars, "--v{i}: var(--v{}) var(--v{});", i - 1, i - 1);
    }
    bomb_vars.push_str("--cyc1: var(--cyc2); --cyc2: var(--cyc1); }");

    // 3. Corrupted `@font-face` WOFF1/WOFF2/base64 payloads + blocked remote URLs.
    let cases = [
        format!(
            "<style>div {{ width: {deep_calc}; height: calc(10pt / 0); padding: min(10pt, max(2em, clamp(1pt, 50%, 9999999pt))); }}</style><div>Calc stress</div>"
        ),
        format!(
            "<style>{bomb_vars} p {{ margin: var(--v25); color: var(--cyc1); padding: var(--cyc1, var(--missing, 4pt)); }}</style><p>Var bomb</p>"
        ),
        String::from(
            r#"<style>
            @font-face { font-family: "Bad1"; src: url("data:font/woff2;base64,d09GMgABAAAAAA==") format("woff2"); }
            @font-face { font-family: "Bad2"; src: url("data:font/woff;base64,d09GRgABAAAAAA==") format("woff"); }
            @font-face { font-family: "Bad3"; src: url("data:font/ttf;base64,!!!not-base64!!!"); }
            @font-face { font-family: "Remote"; src: url("https://evil.example/font.woff2") format("woff2"); }
            @font-face { font-family: "Traversal"; src: url("../../../../Windows/Fonts/arial.ttf"); }
            p { font-family: "Bad1", "Bad2", "Bad3", "Remote", "Traversal", sans-serif; }
        </style><p>Fallback works safely.</p>"#,
        ),
    ];

    for (idx, html) in cases.iter().enumerate() {
        let pdf = engine
            .render_html_with(html, &opts)
            .unwrap_or_else(|e| panic!("adversarial modern CSS case #{idx} failed: {e}"));
        assert_valid_pdf_bytes(&pdf, &format!("modern css adversarial #{idx}"));
    }
}
