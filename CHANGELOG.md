# Changelog

All notable changes to Charta are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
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
