# Charta — Progress & Working Methodology

> **Living handoff file (<100 lines).** Read this first at the start of every milestone chat and update it before committing at the end of each milestone.

## 1. Vision & Non-Negotiable Invariants
- **Goal:** Pure-Rust, fragmentation-first HTML+CSS Paged Media to PDF engine (`charta` crate, `charta` CLI, PyO3 `abi3` Python wheel, `charta-wasm` browser/edge/universal WASM).
- **Invariants:** `#![forbid(unsafe_code)]` across all 7 core Rust crates, zero C/browser dependencies, flat arena storage (`NodeId`, etc.), byte-for-byte deterministic PDF output, explicit resource budgets (`max_dom_nodes`, `max_pages`, `max_nesting_depth`), zero warnings under `cargo test` + workspace pedantic Clippy lints.

## 2. Working Methodology (Speed + Low Token Cost)
- **Repo-as-Memory:** Keep project state here instead of relying on long chat histories.
- **1 Chat = 1 Milestone:** Finish the active milestone, run `cargo test`, update `PROGRESS.md`, `git commit`, then tell the user to start a fresh chat for the next milestone. Use `/compact` only if a single milestone chat gets long.
- **Surgical Subagents:** Use subagents *only* for (a) read-only crate API research (return compact summaries) or (b) 2 zero-overlap parallel crates.
- **Autonomy & Guidance:** When a technical or workflow decision is clear, **inform the user and proceed without asking for confirmation**. Actively guide the user on what to do next.
- **Dependency Hygiene:** Batch `cargo fetch` once per milestone (outside sandbox), then build/test with `cargo test --offline` inside sandbox.

## 3. Local Windows Environment Notes
- **Workspace:** `C:\Users\onali\Work\rust\charta`
- **Toolchain:** `rustc 1.100.1` (`stable-x86_64-pc-windows-msvc`), Python `3.14.10`, `uv`, `maturin`, `git 2.55.0`.
- **Sandboxed Cargo Build/Test (PowerShell):**
  ```powershell
  $msvc = "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC\14.44.35207"
  $sdk  = "C:\Program Files (x86)\Windows Kits\10\Lib\10.0.26100.0"
  $env:PATH = "$env:USERPROFILE\.cargo\bin;$msvc\bin\Hostx64\x64;$env:PATH"
  $env:LIB  = "$msvc\lib\x64;$sdk\um\x64;$sdk\ucrt\x64"
  cargo test --offline
  ```

## 4. Crate & Package Map
- `charta-dom` — Flat Arena DOM (`Document`, `NodeId`, `Node`, `ElementData`, `html5ever` `TreeSink` parser, `serialize_svg`, chunked `max_dom_nodes` budget safe across popped `head_elem`/formatting handles, iterative `max_depth()`).
- `charta-css` — Print CSS types (`Arc<[String]>` zero-copy `font_family`, `@page`/margin boxes/`@font-face`/tables/Flex/Grid/GCPM), `cssparser` parser, `calc()`/`min()`/`max()`/`clamp()` AST + dimensional checking (`calc.rs`), CSS custom properties (`--*`) & cycle/size-bounded `var()` substitution (`vars.rs`), O(1) precomputed `DomIndex` sibling indices + rightmost-tag `RuleIndex` + optional `parallel` Rayon selector matching.
- `charta-layout` — Fragmentation-first layout & pagination (`FontContext` with `new_without_system_fonts()`, automatic empty-generic-family fallback, lock-free per-worker `thread_local!` `WorkerFontSync`, `@font-face` loader with pure-Rust `wuff` WOFF1/WOFF2 decompression + `FontInfoOverride` + per-document isolation in `fonts.rs`, `parley 0.14`, `taffy 0.9.2`, optional `parallel`/`system-fonts` features, WASM-safe `Stopwatch`, `LayoutTimings`, `max_nesting_depth` guard, `LayoutDocument`).
- `charta-paint` — Per-page `PageDisplayList` & `DrawCommand` builder (optional `parallel` Rayon page fan-out).
- `charta-pdf` — Pure-Rust `krilla 0.8.2` + `krilla-svg 0.8.1` PDF backend with content-hash font deduplication, custom font forwarding to `usvg::fontdb` for system-font-free inline `<svg><text>`, deterministic output, links, Named Destinations, and `/Outlines` bookmarks.
- `charta` — Public `Engine` (`new_without_system_fonts()`, lock-free `FontContext` cloning, `render_html_profiled`, `render_batch`, `extra_stylesheets`, `RenderProfile` + folded stacks + interactive SVG flamegraphs, `parallel`/`system-fonts` Cargo features), `ResourceLimits`.
- `charta-cli` — `charta <input.html> [-o <out.pdf>] [--profile] [--flamegraph <out.svg>] [--folded <out.folded>] [--runs <N>]`.
- `crates/charta-py` + `python/charta` + `pyproject.toml` — PyO3 `0.28` `abi3-py39` wheel (`from charta import HTML, CSS, Engine, render, render_batch`) with GIL release (`py.detach`).
- `crates/charta-wasm` — Pure-Rust `wasm32-unknown-unknown` browser/edge (`js` via `wasm-bindgen`: `ChartaEngine`, `WasmRenderResult`, `render`, `version`) & universal zero-import (`raw-abi`) WebAssembly crate (`~2.02 MiB` gzipped), browser & Cloudflare Worker examples, plus `wasmtime` end-to-end & cross-arch determinism suite (`tests/verify_wasm.py`).
- `fuzz/` + `crates/charta/tests/fuzz_stress.rs` — `cargo-fuzz` (`libfuzzer-sys`) targets + deterministic in-workspace adversarial & grammar fuzz suite.

## 5. Milestone Roadmap
- [x] **Milestone 0 (Done):** Workspace scaffold, 7 crates, Phase 1a PDF 1.4 emitter, Phase 0 benchmark corpus (`benchmarks/`).
- [x] **Milestone 1 (Done):** `charta-dom` (`html5ever 0.39` Arena DOM) + `charta-css` (`cssparser 0.36`, selectors, cascade, `@page`, `@media print`) (19/19 tests).
- [x] **Milestone 2 (Done):** `charta-layout` (`parley 0.14` shaping/wrapping, box model, line-level `orphans`/`widows` & `break-*`) + `charta-paint` + `charta-pdf` (`krilla 0.8.2` deterministic backend) (25/25 tests).
- [x] **Milestone 3 (Done — Phase 2a):** Full HTML tables (`table.rs`: `colspan`/`rowspan`/`rowspan="0"`, `auto`/`fixed`, collapsed borders, repeating `<thead>`/`<tfoot>`, rowspan-safe pagination, nested tables) (33/33 tests).
- [x] **Milestone 4 (Done — Phase 2b):** Flexbox & CSS Grid (`taffy 0.9.2`), PNG/JPEG/inline-SVG media + `object-fit`, `border-radius`, `letter-spacing`, `--visual-diff` harness (39/39 tests).
- [x] **Milestone 5 (Done — Phase 3):** CSS Paged Media mastery (all 16 `@page` margin boxes, `:first`/`:left`/`:right`/`:blank`, named pages, `running()`, `string-set`, `counter(page|pages)`, URI & `#id` links, Named Destinations, `/Outlines` bookmarks) (46/46 tests).
- [x] **Milestone 6 (Done — Phase 4):** Stage profiler & interactive SVG flamegraphs (`--profile`, `--flamegraph`), Rayon parallelism + O(1) `DomIndex` + `RuleIndex` + lock-free per-worker `FontContext` + content-hash font dedup (114-page `02_financial_report.html` dropped **472.6 ms → 240.6 ms** warm CLI with 100% identical SHA-256; table sizing 5.1x, CSS cascade 4.5x, cell layout 4.0x), `fuzz/` targets + adversarial stress suite (caught & fixed deep-nesting stack overflow via `max_nesting_depth` + `taffy` grid repeat overflow), and PyO3 `0.28` `abi3-py39` wheel (`4.19 MB`, 7/7 pytest on Python 3.14; `01_invoice` 5.20 ms, `02_financial_report` 272.3 ms in-process); **50/50 Rust tests + 7/7 Python tests, 0 Clippy warnings**.
- [x] **Milestone 7 (Done — Phase 5a):** Modern CSS & Web Fonts: `calc()`/`min()`/`max()`/`clamp()` with dimensional checking & mixed `%`+length `SizeValue::Calc` across Block/Flex/Grid/Table/Media/`@page` (`calc.rs`), CSS custom properties (`--*`) & cycle/billion-laughs-safe `var(--name, fallback)` with zero-cost fast path (`vars.rs`, including `@page` & margin boxes), and `@font-face` (`TTF`/`OTF`/`TTC`/`WOFF`/`WOFF2` via pure-Rust `wuff 0.2.10`, data URIs + `base_dir` files, `fontique::FontInfoOverride` family/weight/style aliasing synced to Rayon workers, strict per-document isolation, `Engine::register_font_with_family` in Rust & Python); **62/62 Rust tests + 8/8 Python tests, 0 Clippy warnings**.
- [x] **Milestone 8 (Done — Phase 5b):** Pure-Rust WebAssembly (`charta-wasm`, `wasm32-unknown-unknown`): Cargo `parallel`/`system-fonts` feature flags across all core crates (zero `rayon`/OS font deps on WASM), WASM-safe `Stopwatch`, `Engine::new_without_system_fonts()` with automatic empty-generic-family fallback & custom font forwarding to `usvg::fontdb` for inline `<svg><text>`, dual-target `crates/charta-wasm` (`js` via `wasm-bindgen` 6.02 MiB / 2.03 MiB gz + zero-import `raw-abi` 5.99 MiB / 2.02 MiB gz), browser & Cloudflare Worker examples, caught & fixed `html5ever` budget-abort `pop()` panic in `charta-dom`, and verified real `wasmtime` execution (7.7 ms warm, 0 host imports) with **100% byte-for-byte SHA-256 identity** against native `x86_64`; **63/63 workspace tests + 3/3 `charta-wasm` tests + `wasmtime` VM check, 0 Clippy warnings across native & `wasm32`**.
- [ ] **Next (Phase 5c+ ideas):** PDF/UA accessibility tagging (`krilla` structure tree + PDF/XMP metadata + `lang`/`alt`/table headers), or visual-diff polish & GitHub Actions release CI (crates.io + PyPI wheels + WASM npm package + CLI binaries).
