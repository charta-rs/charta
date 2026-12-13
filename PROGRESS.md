# Charta — Progress & Working Methodology

> **Living handoff file (<100 lines).** Read this first at the start of every milestone chat and update it before committing at the end of each milestone.

## 1. Vision & Non-Negotiable Invariants
- **Goal:** Pure-Rust, fragmentation-first HTML+CSS Paged Media to PDF engine (`charta` crate, `charta` CLI, future PyO3 Python wheel & WASM).
- **Invariants:** `#![forbid(unsafe_code)]`, zero C/browser dependencies, flat arena storage (`NodeId`, etc.), deterministic PDF output, explicit resource budgets (`max_dom_nodes`, `max_pages`), zero warnings under `cargo test` + workspace pedantic Clippy lints.

## 2. Working Methodology (Speed + Low Token Cost)
- **Repo-as-Memory:** Keep project state here instead of relying on long chat histories.
- **1 Chat = 1 Milestone:** Finish the active milestone, run `cargo test`, update `PROGRESS.md`, `git commit`, then tell the user to start a fresh chat for the next milestone. Use `/compact` only if a single milestone chat gets long.
- **Surgical Subagents:** Use subagents *only* for (a) read-only crate API research (return compact summaries) or (b) 2 zero-overlap parallel crates. Reserve swarms (`/teamwork`) for Phase 2–3 only if parallel multi-feature sprints are needed.
- **Autonomy & Guidance:** When a technical or workflow decision is clear, **inform the user and proceed without asking for confirmation**. Actively guide the user on what to do next (e.g., when to open a fresh chat, open a rendered PDF, or install a tool).
- **Dependency Hygiene:** Batch `cargo fetch` once per milestone (outside sandbox), then build/test with `cargo test --offline` inside sandbox.

## 3. Local Windows Environment Notes
- **Workspace:** `C:\Users\onali\Work\rust\charta`
- **Toolchain:** `rustc 1.100.1` (`stable-x86_64-pc-windows-msvc`), Python `3.14.10`, `uv`, `git 2.55.0`.
- **Sandboxed Cargo Build/Test (PowerShell):**
  ```powershell
  $msvc = "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC\14.44.35207"
  $sdk  = "C:\Program Files (x86)\Windows Kits\10\Lib\10.0.26100.0"
  $env:PATH = "$env:USERPROFILE\.cargo\bin;$msvc\bin\Hostx64\x64;$env:PATH"
  $env:LIB  = "$msvc\lib\x64;$sdk\um\x64;$sdk\ucrt\x64"
  cargo test --offline
  ```

## 4. Crate Map
- `charta-dom` — Flat Arena DOM (`Document`, `NodeId`, `Node`, `ElementData`, `html5ever` `TreeSink` parser with SVG attribute prefix preservation, `serialize_svg`, chunked node budget).
- `charta-css` — Print CSS types (`Pt`, `Color`, `Edges`, `Borders`, `CornerRadii`, `PageSize`, `PageStyle`, `MarginBoxKind`, `ComputedStyle`), `cssparser` stylesheet/`@page`/`@media` parser (16 `@page` margin boxes, `:first`/`:left`/`:right`/`:blank` & named page selectors with CSS Paged Media §6.2 specificity), selector matcher (including `:nth-child`), UA+author+inline cascade (`StyleTree::resolve_page`), table/sizing/border-radius/letter-spacing/object-fit, full Flexbox & CSS Grid properties, and GCPM properties (`page`, `position: running()`, `string-set`, `content`, `counter-reset`/`counter-increment`, `bookmark-*`, `break-before`/`break-after: left|right`).
- `charta-layout` — Fragmentation-first layout & pagination (`FontContext`, `parley 0.14` + `fontique 0.14` shaping/wrapping/intrinsic widths with link-span tracking, CSS box model & sliced backgrounds/borders/rounded corners, line-level `orphans`/`widows` & `break-*` including `:blank` page insertion, full HTML table engine in `table.rs`, `taffy 0.9.2` Flexbox & Grid engine in `taffy_layout.rs`, PNG/JPEG/inline-SVG replaced media & `object-fit` in `media.rs`, two-phase 16 `@page` margin box / named page / `running()` / `string-set` / `counter(page|pages)` / link / anchor / bookmark engine in `paged.rs`, `LayoutDocument`).
- `charta-paint` — Per-page `PageDisplayList` (commands + `LinkAnnotation`s) & `DrawCommand` (`FillRect`, `FillRoundedRect`, `StrokeRoundedRect`, `StrokeLine`, `DrawGlyphRun`, `DrawImage`).
- `charta-pdf` — Pure-Rust `krilla 0.8.2` + `krilla-svg 0.8.1` (`usvg 0.47`) PDF backend (deterministic output, OpenType font subsetting, variable fonts, `/ToUnicode`, vector/rounded rects, dashed/dotted/double/solid borders, PNG/JPEG raster XObjects, vector SVG with system fontdb text, URI & internal `#id` link annotations, PDF Named Destinations, hierarchical `/Outlines` bookmarks, document metadata).
- `charta` — Public `Engine`, `RenderOptions` (including opt-in `base_dir` for local `<img>`), `ResourceLimits`, `render()`.
- `charta-cli` — `charta <input.html> -o <output.pdf>` CLI.

## 5. Milestone Roadmap
- [x] **Milestone 0 (Done):** Workspace scaffold, 7 crates, Phase 1a PDF 1.4 emitter (0.17 ms invoice render, 7/7 tests), Phase 0 benchmark corpus (`benchmarks/`).
- [x] **Milestone 1 (Done):** `charta-dom` (`html5ever 0.39` `TreeSink` into Arena DOM with chunked `max_dom_nodes` enforcement) + `charta-css` (`cssparser 0.36` stylesheet/`@page`/`@media print`, compound+combinator selectors, specificity, UA+author+inline+`!important` cascade, inheritance, colors, fonts, margins/padding/borders) wired into `charta` (0.76 ms invoice render, 19/19 tests, 0 Clippy warnings).
- [x] **Milestone 2 (Done):** `charta-layout` (`parley 0.14` + `fontique 0.14` shaping/wrapping, box model, margin collapsing, box-decoration slicing, line-level pagination with `orphans`/`widows` and `break-before`/`break-after`/`break-inside`, `<li>` bullets, `<tr>` row preview) + `charta-paint` (`FillRect`/`StrokeLine`/`DrawGlyphRun`) + `charta-pdf` (`krilla 0.8.2` deterministic backend with embedded subsetted OpenType/variable fonts). Visually inspected all 5 corpus PDFs (`01_invoice` 11.1 ms cold CLI / 32.8 KB; 174-page `02_financial_report` ~353–405 ms; 25/25 tests, 0 Clippy warnings).
- [x] **Milestone 3 (Done — Phase 2a):** Full HTML tables in `charta-layout/src/table.rs` (HTML5 `colspan`/`rowspan`/`rowspan="0"` grid occupancy, `table-layout: auto`/`fixed` column sizing with cached `parley` `ContentWidths`, `border-collapse: collapse` CSS 2.1 §17.6.2.1 conflict resolution + `separate` `border-spacing`, repeating `<thead>`/`<tfoot>` across page breaks, rowspan-safe cluster pagination, `<caption>`, `vertical-align`, nested tables) + `charta-css` table properties, `width`/`margin: auto`, `border-style: hidden`, `text-transform`, and `:nth-child(...)` zebra striping. Visually inspected `01_invoice`, 114-page `02_financial_report` (~432 ms cold CLI / 374.5 KB), and complex table showcase PDF; 33/33 tests, 0 Clippy warnings.
- [x] **Milestone 4 (Done — Phase 2b):** Flexbox & CSS Grid via `taffy 0.9.2` (`taffy_layout.rs` with `parley` intrinsic leaf sizing, row/track band pagination, and multi-column item fragmentation across pages) + PNG/JPEG/SVG replaced elements (`media.rs` data URIs + opt-in `base_dir`, `imagesize`, `object-fit`, `krilla-svg 0.8.1` + `usvg 0.47` with system `fontdb`) + `border-radius` & `letter-spacing`. Upgraded `benchmarks/bench.py` with `--visual-diff` (WeasyPrint when GTK3 is present + Headless Chromium/Edge reference): `01_invoice` 34 ms vs 2,350 ms (98.02% match), `03_resume_flex` 40 ms vs 2,580 ms (93.72% match), `05_styled_svg_report` 83 ms vs 2,423 ms (97.18% match), `02_financial_report` 502 ms / 374 KB vs 4,476 ms / 5.76 MB; 39/39 tests, 0 Clippy warnings.
- [x] **Milestone 5 (Done — Phase 3):** CSS Paged Media mastery (`charta-css` + `charta-layout/src/paged.rs` + `charta-pdf`): all 16 `@page` margin boxes with W3C §5.2 variable dimension sizing, `:first`/`:left`/`:right`/`:blank` page selectors (including `break-before`/`break-after: left|right` blank page insertion), named pages (`page: <name>` with mixed portrait/landscape MediaBox), `position: running()` + `element()`, `string-set` + `string(name, first|start|last|first-except)`, `counter(page)`/`counter(pages)` (decimal/leading-zero/Roman/alpha + `counter-reset: page`), external URI & internal `#id` PDF link annotations + Named Destinations, and hierarchical PDF bookmarks (`/Outlines` from `h1`–`h6` + `bookmark-level`/`bookmark-label`/`bookmark-state`). Visually inspected `04_contract_paged` (29.4 ms), 114-page `02_financial_report` with live headers/footers (531 ms / 396 KB), and 4-page portrait+landscape showcase PDF (25.4 ms, PDFium outline verified); 46/46 tests, 0 Clippy warnings.
- [ ] **Milestone 6 (Next — Phase 4):** Profiling/flamegraphs, Rayon parallelism, fuzzing, and PyO3 drop-in Python wheel (`from charta import HTML`).
