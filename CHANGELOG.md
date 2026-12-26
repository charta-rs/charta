# Changelog

All notable changes to Charta are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.4.0] - 2026-12-26

### Added
- **Safe Opt-In Virtual Resource Loading (`charta-layout`, `charta-pdf`, `charta-py`, `charta-wasm`):**
  - Added `ResourceKind::{Stylesheet, Font, Image, Attachment}`, `ResourceLoader: Send + Sync`, and `MemoryResourceLoader` (exact + stripped query/fragment + `./` normalized lookup) queried before `base_dir` across `<link rel="stylesheet">`, recursive `@import` (with virtual URL cycle protection), `@font-face`, `<img>`, CSS `background-image`, `list-style-image`, and `<link rel="attachment">`, keeping Charta strictly offline by default.
  - Added Python `resources: Mapping[str, bytes | str]` (zero GIL overhead) and WeasyPrint-compatible `url_fetcher` callback (accepting `bytes`, `str`, WeasyPrint `{"string": ...}` / `{"file_obj": ...}` dicts, file-like objects, or `None`) across `HTML`, `Engine`, and module render helpers.
  - Added WASM `ChartaEngine::{registerResource, clearResources}` and `CoreWasmEngine::{register_resource, clear_resources}`.
- **Modern CSS Color 4, Visual Effects, Variable Fonts, Bookmarks & Multilingual Hyphenation (`charta-css`, `charta-layout`, `charta-paint`, `charta-pdf-backend`):**
  - Full CSS Color 4 & 5 color parsing and gamut-clamped sRGB conversion (`crates/charta-css/src/color4.rs`): `hsl()`/`hsla()`, `hwb()`, `oklab()`, `oklch()`, `lab()`, `lch()`, and `color-mix(in <space> [<hue> hue], ...)`.
  - Native PDF blend modes (`mix-blend-mode` — all 16 W3C/PDF modes wired through stacking contexts, fragment layers, display lists, and `krilla::blend::BlendMode`), vector `text-shadow` (reverse author order, artifact-tagged for PDF/UA-1, multi-pass soft halo when blurred), `font-variation-settings` (forwarded to `parley` `FontVariations`), and `-weasy-bookmark-{level,label,state}` aliases.
  - Expanded embedded pure-Rust Knuth-Liang hyphenation (`crates/charta-layout/src/hyphenation.rs`) with Spanish (`es`), Italian (`it`), Dutch (`nl`), and Portuguese (`pt`) pattern tables alongside `en`, `de`, and `fr`.
- **`Document::overlay` Watermark & Letterhead Stamping (`charta-pdf`, `charta-cli`, `charta-py`, `charta-wasm`):**
  - Added `OverlayMode::{Background, Foreground}` and `Document::overlay(&self, overlay, mode)` cycling overlay pages modulo `overlay.page_count()` (supporting 1-page stamps and 2-page recto/verso stationery), automatically retagging overlay draw commands as PDF/UA-1 artifacts (`ArtifactKind::Background` / `PaginationOther`), aligning onto prepress `trim_box` offsets, resetting CMYK state at boundaries, and deduplicating embedded SVG fonts.
  - Exposed via CLI (`--watermark-html <file>` and `--background-html <file>`, tracked in `charta watch`), Python (`Document.overlay(other, background=...)`), and WASM (`WasmDocument.overlay(other, background)`).
- **WASM Playground & Migration Guide Refresh (`playground/`, `docs/weasyprint-migration.md`):**
  - Added `PDF/A-2a`, `PDF/A-3a`, `PDF/A-4`, `PDF/A-4f`, and `PDF/A-4e` profile selectors, optional 1-based Page Range slicing (`layoutDocument` + `renderPages`), and a new `Editorial & Pre-Press Showcase` preset to the WASM Playground; added end-to-end regression suite `crates/charta/tests/v04_features.rs`.

### Performance
- **Text Shaping & Font Fallback Optimization (`crates/charta-layout`):**
  - Pre-warmed `fontique`'s default (`locale = None`) `FallbackMap` entries for common Unicode scripts (`Latn`, `Zyyy`, `Zinh`, `Hani`, `Cyrl`, `Grek`, `Arab`, `Hebr`, `Deva`, `Thai`) once per system-font `Collection`, eliminating repeated uncached Fontconfig `FcFontMatch` calls triggered by `<html lang="...">` on untracked locales, and added a single-text-item fast path in `PreparedInline::prepare_with_indent` avoiding duplicate style resolution and span pushes (100% byte-for-byte identical SHA-256 PDF output):
  - `benchmarks/corpus/02_financial_report.html` (114 pages / 2,600 rows): `2,437.32 ms -> 522.23 ms` (**4.67x faster**; `table sizing` `1,788.02 ms -> 45.64 ms`, **39.2x faster**)
  - `templates/multipage-report.html` (6 pages): `127.72 ms -> 39.76 ms` (**3.21x faster**)
  - `templates/invoice-factur-x.html` (1 page): `47.35 ms -> 15.87 ms` (**2.98x faster**)
  - `templates/resume.html` (1 page): `29.76 ms -> 13.23 ms` (**2.25x faster**)

## [0.3.0] - 2026-12-25

### Added
- **Modern CSS Selectors, Cascade & Nesting (`charta-css`):**
  - Selectors Level 4 pseudo-classes `:not(<selector-list>)`, `:is(<selector-list>)`, `:where(<selector-list>)` with exact W3C specificity (`:where()` = `(0,0,0)`, `:is()`/`:not()` = max argument specificity, forgiving lists for `:is`/`:where`, unforgiving for `:not`, nesting capped at 32); structural pseudo-classes `:only-child`, `:first-of-type`, `:last-of-type`, `:only-of-type`, `:empty`, `:nth-last-child(An+B)`, `:nth-of-type(An+B)`, `:nth-last-of-type(An+B)`; and `::first-letter` / `::first-line` pseudo-elements (`StyleTree::first_letter_style`, `StyleTree::first_line_style`).
  - `@layer` cascade layers (statement `@layer a, b;`, block `@layer name { ... }`, anonymous `@layer { ... }`, nested `@layer a.b { ... }`, post-order layer tree ranking with reversed `!important` precedence, `@page` layer ordering, and leading `@layer` in `@import`).
  - `@supports` feature queries (`(prop: value)`, `not`, `and`, `or`, nested parentheses) evaluated against Charta's supported properties, and CSS Nesting desugared during parsing with token-aware `&` substitution (depth-capped at 32).
- **Multi-Column Layout, `box-decoration-break: clone` & Form Controls (`charta-css`, `charta-layout`):**
  - CSS Multi-column Layout Level 1 (`crates/charta-layout/src/multicol.rs`): `column-count`, `column-width`, `columns` shorthand, `column-gap`, `column-rule` (width/style/color incl. CMYK), `column-span: all` segmentation, `column-fill: auto | balance` (binary-search height balancing), RTL column ordering, and cross-page fragmentation.
  - `box-decoration-break: slice | clone` repeating borders, padding, corner radii, and backgrounds cleanly on each fragmented page/column slice.
  - Static print rendering for HTML form controls (`crates/charta-layout/src/forms.rs`): `<input>` (`text`, `email`, `url`, `tel`, `search`, `number`, `date`, `time`, `password` masked with pure vector dots, `checkbox` with pure vector checkmark, `radio`, `submit`/`button`/`reset`, `range`, `hidden` omitted), `<textarea>`, `<select>` (with pure vector dropdown triangle), `<button>`, `<progress>`, `<meter>`, and `<fieldset>`/`<legend>` print defaults, plus font-coverage fallbacks for synthesized list markers and ellipses under PDF/UA-1.
- **Pure-Rust Hyphenation & Inline Typography (`charta-layout`, `charta-css`):**
  - Self-contained Knuth-Liang hyphenation engine (`crates/charta-layout/src/hyphenation.rs`, zero new dependencies, `wasm32`-compatible via `OnceLock`) with embedded English (`en`/`en-US`/`en-GB`), German (`de`), and French (`fr`) pattern tables, `HyphensMode::{None, Manual, Auto}`, `\u{00AD}`/`&shy;` handling, `strip_soft_hyphens`, and `split_at_best_hyphen`.
  - Wired `hyphens`, `font-feature-settings`, `font-variant-numeric` (`tnum`/`pnum`/`lnum`/`onum`/`frac`/`afrc`/`zero`), `word-spacing`, `text-overflow: ellipsis` (`…` with `...` fallback), and `::first-letter` / `::first-line` styling into `parley` inline shaping (`shape_inline_entries_with_pseudos`).
- **Pre-Press Print Marks, Native `DeviceCMYK`, `outline` & `clip-path` (`charta-css`, `charta-layout`, `charta-paint`, `charta-pdf-backend`):**
  - `@page { bleed: auto | <length>; marks: none | [crop || cross]; }` with `PrepressSettings`, expanded `/MediaBox`, `krilla` `with_trim_box` / `with_bleed_box`, vector crop ticks & registration crosshairs tagged as PDF/UA pagination artifacts, and shifted links/anchors/bookmarks (zero-overhead identity path when unset).
  - Native `DeviceCMYK` color emission via `device-cmyk(c m y k [/ alpha])` (`CmykColor`, `ColorSpec`, `ColorValue::Cmyk`) across page/box backgrounds, borders, outlines, column rules, and text runs in non-PDF/A documents, with automatic `cmyk.to_srgb()` fallback under PDF/A standards.
  - `outline` (`outline-width`, `outline-style`, `outline-color`, `outline-offset`, shorthand) with solid/dashed/dotted/double rounded strokes and zero layout impact; `clip-path` (`inset()`, `circle()`, `ellipse()`, `polygon()`) translated to native `krilla` `Surface::push_clip_path`.
- **Enterprise PDF Standards & Multi-Step `Document` API (`charta-pdf-backend`, `charta-pdf`, `charta-py`, `charta-wasm`):**
  - Added `PdfStandard::{PdfA2a, PdfA3a, PdfA4, PdfA4f, PdfA4e}` (mapped to `krilla 0.8.2` `Archival::{A2_A, A3_A, A4, A4F, A4E}`, including `%PDF-2.0` output and omitted `/Info` for PDF/A-4*) plus `PdfStandard::parse` / `as_str`.
  - Added multi-step `Document` & `PageInfo` API (`Engine::render_document`, `Engine::render_document_with`, `Engine::merge_htmls`, `Document::slice_pages`, `Document::to_pdf_pages`, `Document::merge`, `Document::merge_to_pdf`) with link/bookmark/anchor remapping, struct-tree merging/pruning, and attachment/font deduplication across Rust, Python (`HTML.render()`, `Document`, `Page`, `Bookmark`, `doc.copy()`, `Document.merge()`), and WASM (`WasmDocument`, `ChartaEngine::{layoutHtml, renderPages, mergeHtmls}`, `raw-abi` standard codes `0..=9`).
- **CLI Live-Reload, Page Slicing & Regression Suites (`charta-cli`, `charta-pdf`):**
  - Added pure-Rust `charta watch` mode (`charta watch <input.html>` / `--watch`) with `--css <file.css>` (repeatable), `--interval-ms <ms>` (default `300`), and `--once`, polling input/stylesheets/attachments/local assets via `std::fs::metadata` with single-line timing output and error resilience.
  - Added CLI enterprise standard flags (`--pdf-a2a`, `--pdf-a3a`, `--pdf-a4`, `--pdf-a4f`, `--pdf-a4e`, `--pdf-standard <name>`) and 1-based `--pages <spec>` page-range slicing (`1-3,5`, `2-`, `-3`).
  - Added regression suites `crates/charta/tests/wpt_paged_media.rs` (12 tests), `crates/charta/tests/enterprise_document_api.rs` (6 tests), and `crates/charta/tests/v03_features.rs` (4 tests) with embedded FIPS 180-4 SHA-256 2x determinism verification.

### Performance
- **Flex/Grid Layout Caching (`crates/charta-layout/src/taffy_layout.rs`):** Added deterministic `TaffySession` memoizing `taffy::compute_layout_with_measure` callbacks, `PreparedInline` text shaping, intrinsic widths, and allocation-free subtree heights across nested blocks/tables/flex/grids (byte-for-byte identical PDF output):
  - `templates/resume.html`: `259.54 ms -> 26.68 ms` (**9.7x faster**, `-89.7%`; `block/flex/text flow` `248.06 ms -> 18.74 ms`)
  - `benchmarks/corpus/03_resume_flex.html`: `108.19 ms -> 14.97 ms` (**7.2x faster**, `-86.2%`)
  - `templates/invoice-factur-x.html`: `92.15 ms -> 39.19 ms` (**2.4x faster**, `-57.5%`)
  - `templates/multipage-report.html`: `113.89 ms -> 112.63 ms` (`-1.1%`, zero regression)

### Fixed
- **CI macOS Runner Pool Timeouts (`.github/workflows/ci.yml`):** Updated both `rust` and `python` matrix jobs from `macos-latest` to `macos-15-intel` to match commit `cd70d9d` in `.github/workflows/release.yml`.
- **Debug Stack Frame Overflow (`crates/charta-layout/src/block.rs`):** Extracted `collect_node` branches into `#[inline(never)]` helpers so `fuzz_stress::deeply_nested_dom_respects_budget_without_stack_overflow` passes cleanly on the default 2 MB debug test stack.

## [0.2.0] - 2026-12-23

### Added
- **Ecosystem & Adoption (Milestone 14):**
  - Real-world HTML+CSS Paged Media template suite (`templates/`) covering commercial B2B invoices with Factur-X / EN 16931 XML (`invoice-factur-x.html` + `invoice-factur-x.xml`), multi-page executive reports with named cover pages, `target-counter()`/`leader()` Tables of Contents, CSS GCPM footnotes, repeating `<thead>`/`<tfoot>` tables, and inline SVG charts (`multipage-report.html`), two-column CSS Grid resumes (`resume.html`), and RTL/BiDi Arabic, Hebrew, and CJK multilingual notices (`rtl-i18n-document.html`), verified end-to-end in `crates/charta/tests/real_world_templates.rs` for layout geometry, PDF/UA-1, PDF/A-2b/3b, and byte-for-byte determinism.
  - Practical WeasyPrint migration guide (`docs/weasyprint-migration.md`) and reproducible head-to-head benchmark suite (`benchmarks/weasyprint_compare.py`, plus `benchmarks/bench.py --suite`) covering drop-in Python API parity, CSS Paged Media differences, safe offline asset patterns, and warm latency / Rayon batch throughput comparisons.
  - Interactive browser-based WebAssembly playground (`playground/`, `scripts/build_playground.py`, and `.github/workflows/pages.yml` for GitHub Pages) powered by `charta-wasm` with bundled DejaVu fonts, shared preset templates, `PDF/UA-1` / `PDF/A-2b` / `PDF/A-3b` Factur-X toggles, custom `.ttf`/`.otf`/`.woff2` font upload, live PDF preview/download, and 2x SHA-256 determinism verification.
- **Enterprise PDF & i18n (Milestone 13):**
  - PDF/A-2b (`PdfStandard::PdfA2b`, ISO 19005-2 Level B) and PDF/A-3b (`PdfStandard::PdfA3b`, ISO 19005-3 Level B) archival conformance validated by `krilla`'s `Archival::A2_B` / `Archival::A3_B` validators: sRGB `OutputIntent`, `pdfaid:part` / `pdfaid:conformance` XMP metadata, deterministic `PdfDateTime` creation/modification dates (explicit, `<meta name="dcterms.created">`/`creation-date`, or `PdfDateTime::EPOCH` fallback), and automatic PDF/A image-interpolation suppression.
  - Embedded file attachments (`PdfAttachment`, `AttachmentRelationship`, `PdfAttachment::factur_x` / `zugferd`, and declarative `<link rel="attachment">`) emitting `/EmbeddedFiles`, `/AF`, `/AFRelationship`, MIME subtypes, descriptions, and modification dates for Factur-X / ZUGFeRD 2.x hybrid electronic invoices across Rust, CLI (`--pdf-a2b`, `--pdf-a3b`, `--creation-date`, `--attach`, `--attach-factur-x`), Python (`Attachment`, `pdf_standard="pdf/a-3b"`), and WASM (`setPdfStandard`, `setCreationDate`, `addAttachment`, `addFacturX`).
  - Full RTL / BiDi & complex script support: CSS `direction` (`ltr`/`rtl`), `unicode-bidi` (`normal`/`embed`/`isolate`/`bidi-override`/`isolate-override`/`plaintext`), `text-align: start | end` (with `start` default), logical box properties (`margin-inline-start/end`, `margin-block-start/end`, `padding-inline-start/end`, `padding-block-start/end`, `border-inline-start/end`), HTML `dir="rtl|ltr|auto"`, `<bdi>`, `<bdo>`, and inherited `lang` wired into `parley` `BaseDirection`, `Language` (`locl` shaping), and BiDi isolate/override controls (with PDF/A-safe `.notdef` filtering); RTL right-side outside list markers, right-to-left table columns & collapsed borders, mirrored RTL flex row flow, and PDF `/ViewerPreferences` `/Direction /R2L` verified across Arabic, Hebrew, and CJK (Chinese/Japanese/Korean).
  - Pure-Rust WebP raster image support (VP8 lossy and VP8L lossless via `imagesize` + `krilla::image::Image::from_webp`) across `<img>`, `data:image/webp;base64,...`, local `base_dir` files, CSS `background-image`, `list-style-image`, and PDF/A-2b/3b.
  - External `<link rel="stylesheet">` and recursive CSS `@import` resolution preserving exact document cascade order alongside `<style>` and `extra_stylesheets`, honoring print `media` queries and `rel="alternate stylesheet"` exclusion, supporting `data:text/css` URIs everywhere (including `wasm32`), enforcing opt-in `base_dir` filesystem isolation, skipping remote `http://`/`https://` URLs offline, and guarding against `@import` cycles.
- **Positioning, Floats & Book Paged Media (Milestone 12):**
  - CSS positioning (`position: relative | absolute | fixed`, `top`/`right`/`bottom`/`left`/`inset` with negative lengths/percentages/`calc()`, and `z-index` stacking contexts): relative visual offsets preserving normal-flow space, out-of-flow absolute placement against the nearest positioned ancestor's padding box (with shrink-to-fit sizing, `left+right`/`top+bottom` stretching, `margin: auto` centering, and nested absolutes), fixed elements repeated on every non-blank page (with PDF/UA artifact tagging on continuation pages), and CSS 2.1 Appendix E `z-index` layer compositing.
  - Generated Tables of Contents via CSS GCPM `target-counter(attr(href), page [, <style>])`, `target-counters()`, `target-text()`, and `leader(dotted | solid | space | "<string>")` resolved in Phase 2 against final display page numbers (honoring `counter-reset: page`), with vertically aligned leader columns, flush-right page numbers, and clickable internal `#id` PDF links.
  - CSS floats (`float: left | right | none`) and `clear: left | right | both | none` with `parley` progressive variable-width line wrapping around active left/right floats, shrink-to-fit sizing, BFC float containment (`overflow: hidden`), and page-break handling.
  - CSS GCPM footnotes (`@page { @footnote { ... } }`, `float: footnote`, `::footnote-call`, `::footnote-marker`, `vertical-align: super | sub`, and `counter(footnote)` including per-page `@page { counter-reset: footnote }`) with bottom-of-page area reservation and call/body co-pagination.
- **Everyday CSS & Typography (Milestone 11):**
  - `text-decoration` shorthand and longhands (`text-decoration-line`, `text-decoration-style` including `solid`/`double`/`dashed`/`dotted`/`wavy`, `text-decoration-color`, `text-decoration-thickness`) with CSS ancestor-color propagation and font-metrics positioning (`<u>`/`<ins>`/`<s>`/`<del>` UA defaults).
  - `white-space` (`normal`, `nowrap`, `pre`, `pre-wrap`, `pre-line`, `break-spaces`), `overflow-wrap`/`word-wrap` (`normal`, `break-word`, `anywhere`), `word-break` (`normal`, `break-all`, `keep-all`), `text-transform: capitalize`, and `text-indent` (lengths, percentages, `calc()`, negative hanging indents) wired natively into `parley`.
  - `overflow: hidden | clip` rounded-corner padding-box clipping, `opacity` isolated transparency groups (block + inline + pagination-safe), and `visibility: hidden | collapse` (preserving layout space while honoring descendant `visibility: visible` overrides).
  - `::before` and `::after` pseudo-elements (including legacy `:before`/`:after`, inline and block display modes, `attr()`, `var()`, and scoped CSS document counters via `counter-reset`/`counter-increment`/`counter()`).
  - Full `list-style` / `list-style-type` (`disc`, `circle`, `square`, `decimal`, `decimal-leading-zero`, `lower-roman`, `upper-roman`, `lower-alpha`, `upper-alpha`, custom strings, `none`), `list-style-position` (`outside` hanging gutter & `inside`), `list-style-image` (`url()`), and HTML `<ol start reversed type>` / `<li value>` attributes with synchronized PDF/UA `ListNumbering`.
  - Multi-layer `background-image` (`linear-gradient`, `repeating-linear-gradient`, `radial-gradient`, `repeating-radial-gradient`, `conic-gradient`, `url()`), `background-size`, `background-position`, `background-repeat`, and full `background` shorthand rendered via native PDF shadings and clipped image tiling.
  - Pure-vector outset and inset `box-shadow` (crisp and multi-shell blurred with rounded corners and even-odd cutout clipping) and 2D `transform` (`translate`, `scale`, `rotate`, `skew`, `matrix`) + `transform-origin` across blocks, flex/grid, tables, and replaced media.

## [0.1.1] - 2026-12-20

### Documentation & Release Engineering
- Updated root `README.md` and npm `charta-pdf` WASM documentation with accurate `charta-pdf` package references, verified Rust (`Engine::render_html_with`) and JS/TS API snippets, badges, and package install tables across crates.io, PyPI, npm, and GitHub Releases.
- Hardened the release workflow with idempotent registry publishing, automatic crates.io HTTP 429 rate-limit retries, and repository-visibility-aware npm provenance flags.

## [0.1.0] - 2026-12-20

### Added
- **Pure-Rust HTML+CSS Paged Media to PDF Engine** (`charta-pdf`, `charta-dom`, `charta-css`, `charta-layout`, `charta-paint`, `charta-pdf-backend`, `charta-cli`) with `#![forbid(unsafe_code)]`, zero browser/C dependencies, byte-for-byte deterministic PDF output, and explicit resource budgets (`max_dom_nodes`, `max_pages`, `max_nesting_depth`).
- **Arena DOM & CSS Cascade:** `html5ever` flat arena DOM, `cssparser` stylesheet engine, `@media print`, `@page`, O(1) sibling index (`DomIndex`), rightmost-tag `RuleIndex`, CSS custom properties (`--*`, `var()`), and dimensional `calc()`/`min()`/`max()`/`clamp()`.
- **Fragmentation-First Layout & Paged Media:** `parley` text shaping and line-level `orphans`/`widows` pagination, full HTML tables (`colspan`/`rowspan`, `auto`/`fixed`, `border-collapse`, repeating `<thead>`/`<tfoot>`), Flexbox and CSS Grid (`taffy`), PNG/JPEG/inline-SVG media with `object-fit`, all 16 `@page` margin boxes, named pages, `running()`, `string-set`, `counter(page|pages)`, URI/`#id` links, Named Destinations, and `/Outlines` bookmarks.
- **Web Fonts (`@font-face`):** Pure-Rust TTF/OTF/TTC/WOFF/WOFF2 loading (`wuff`), `data:` URI & file loading, per-document font isolation, and explicit font registration (`Engine::register_font` / `register_font_with_family`).
- **PDF/UA-1 (ISO 14289-1) Accessibility & XMP Metadata:** Zero-overhead-when-off structure tree tagging (`PdfStandard::{Standard, Tagged, PdfUa1}`), artifact tagging for margin boxes/borders/decorative media/repeated headers, strict `Accessibility::UA1` validation, and XMP metadata extraction/overrides across Rust, CLI, Python, and WASM.
- **Performance, Profiling & Fuzzing:** Lock-free Rayon parallelism across selector matching, tables, margin boxes, painting, and batch rendering; built-in stage profiler, folded stacks, and interactive SVG flamegraphs (`--profile`, `--flamegraph`, `--folded`); `cargo-fuzz` targets and in-workspace adversarial stress suite.
- **Python Bindings (`charta-pdf` PyO3 `abi3-py39` wheel on PyPI):** Drop-in WeasyPrint-compatible `HTML`/`CSS` API (`from charta import HTML, CSS`) plus `Engine`, `render`, `render_batch`, and `render_profiled` with GIL release.
- **WebAssembly (`charta-pdf` on npm / `crates/charta-wasm`):** Pure-Rust `wasm32-unknown-unknown` builds for browsers/edge (`js` via `wasm-bindgen`, multi-target `web`/`bundler`/`nodejs` npm package) and standalone runtimes (`raw-abi` zero-import ABI), verified byte-for-byte SHA-256 identical to native `x86_64`.
- **Release & Distribution Automation:** GitHub Actions CI & release pipelines (workspace, Python wheels, npm WASM package, crates.io publishing, cross-platform CLI binaries), release preflight validator, and multi-page visual-diff / determinism regression harness.
