# Charta — Progress & Working Methodology

> **Living handoff file (<100 lines).** Read this first at the start of every milestone chat and update it before committing at the end of each milestone.

## 1. Vision & Non-Negotiable Invariants
- **Goal:** Pure-Rust, fragmentation-first HTML+CSS Paged Media to PDF engine (`charta` crate, `charta` CLI, PyO3 `abi3` Python wheel, future WASM).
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
- `charta-dom` — Flat Arena DOM (`Document`, `NodeId`, `Node`, `ElementData`, `html5ever` `TreeSink` parser, `serialize_svg`, chunked `max_dom_nodes` budget, iterative `max_depth()`).
- `charta-css` — Print CSS types (`Arc<[String]>` zero-copy `font_family`, `@page`/margin boxes/`@font-face`/tables/Flex/Grid/GCPM), `cssparser` parser, `calc()`/`min()`/`max()`/`clamp()` AST + dimensional checking (`calc.rs`), CSS custom properties (`--*`) & cycle/size-bounded `var()` substitution (`vars.rs`), O(1) precomputed `DomIndex` sibling indices + rightmost-tag `RuleIndex` + Rayon-parallel selector matching.
- `charta-layout` — Fragmentation-first layout & pagination (`FontContext` + lock-free per-worker `thread_local!` `WorkerFontSync`, `@font-face` loader with pure-Rust `wuff` WOFF1/WOFF2 decompression + `FontInfoOverride` + per-document isolation in `fonts.rs`, `parley 0.14`, `taffy 0.9.2` with clamped grid repeats & `SizeValue::Calc`, Rayon-parallel table row building / sizing / cell layout / margin boxes, `LayoutTimings`, `max_nesting_depth` guard, `LayoutDocument`).
- `charta-paint` — Rayon-parallel per-page `PageDisplayList` & `DrawCommand` builder.
- `charta-pdf` — Pure-Rust `krilla 0.8.2` + `krilla-svg 0.8.1` PDF backend with content-hash font deduplication across worker contexts, deterministic output, links, Named Destinations, and `/Outlines` bookmarks.
- `charta` — Public `Engine` (lock-free `FontContext` cloning, `render_html_profiled`, `render_batch`, `extra_stylesheets`, `RenderProfile` + folded stacks + interactive SVG flamegraphs), `ResourceLimits` (`max_dom_nodes`, `max_pages`, `max_nesting_depth`).
- `charta-cli` — `charta <input.html> [-o <out.pdf>] [--profile] [--flamegraph <out.svg>] [--folded <out.folded>] [--runs <N>]`.
- `crates/charta-py` + `python/charta` + `pyproject.toml` — PyO3 `0.28` `abi3-py39` wheel (`from charta import HTML, CSS, Engine, render, render_batch`) with GIL release (`py.detach`).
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
- [ ] **Next (Phase 5b+ ideas):** WASM browser/edge build (`charta-wasm`, now directly unlocked by `@font-face` / explicit font loading), PDF/UA accessibility tagging (`krilla` structure tree + PDF/XMP metadata), or visual-diff polish & GitHub Actions release CI (crates.io + PyPI wheels + CLI binaries).
