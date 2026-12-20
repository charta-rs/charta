# Charta — Agent Instructions

Pure-Rust, fragmentation-first HTML+CSS Paged Media to PDF engine (`charta-pdf` on crates.io/PyPI/npm, `charta-cli`, `charta-wasm` raw-abi). For release history and public API overview, see `CHANGELOG.md` and `README.md`.

## Non-Negotiable Invariants
- `#![forbid(unsafe_code)]` across all 7 workspace crates (`charta-dom`, `charta-css`, `charta-layout`, `charta-paint`, `charta-pdf-backend`, `charta-pdf`, `charta-cli`).
- Zero C/browser dependencies; pure-Rust stack (`html5ever`, `cssparser`, `parley`, `taffy`, `wuff`, `krilla`, `krilla-svg`).
- Flat arena storage (`NodeId`, `StructNodeId`, etc.), byte-for-byte deterministic PDF output (verified identical across `x86_64` and `wasm32`), and explicit untrusted-input budgets (`max_dom_nodes`, `max_pages`, `max_nesting_depth`).
- Zero warnings under `cargo test`, `cargo clippy --workspace --all-targets` (pedantic workspace lints), `cargo fmt --check`, and `wasm32-unknown-unknown` builds.

## Workspace Layout
- `crates/charta-dom` — Arena DOM (`html5ever`) + node/depth budgets.
- `crates/charta-css` — Indexed/Rayon-parallel CSS cascade, `@page`, `var(--*)`, `calc()`/`min()`/`max()`/`clamp()`.
- `crates/charta-layout` — Fragmentation-first block/inline/table/flex/grid/media/paged layout, `@font-face`, PDF/UA `StructTree`.
- `crates/charta-paint` — Parallel per-page `PageDisplayList` with semantic & artifact tags.
- `crates/charta-pdf-backend` — Deterministic `krilla` + `krilla-svg` emitter, links, outlines, XMP, PDF/UA-1.
- `crates/charta` (`charta-pdf`) & `crates/charta-cli` — Public `Engine`, profiler/flamegraphs, CLI binary.
- `crates/charta-py` (`python/`) & `crates/charta-wasm` — Excluded from root workspace; PyO3 `abi3-py39` wheel and `wasm32` (`js` + zero-import `raw-abi`) packages.

## Build, Test & Workflow
- **Dependency hygiene:** Run `cargo fetch` once per milestone (outside sandbox), then build/test offline inside sandbox.
- **Sandboxed Windows PowerShell test command:**
  ```powershell
  $msvc = (Get-ChildItem "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC" | Sort-Object Name -Descending | Select-Object -First 1).FullName
  $sdk  = (Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\Lib" | Sort-Object Name -Descending | Select-Object -First 1).FullName
  $env:PATH = "$env:USERPROFILE\.cargo\bin;$msvc\bin\Hostx64\x64;$env:PATH"
  $env:LIB  = "$msvc\lib\x64;$sdk\um\x64;$sdk\ucrt\x64"
  cargo test --offline
  ```
- **Release preflight:** `python scripts/check_release.py`
- **Milestone hygiene:** 1 chat = 1 milestone. When finishing a milestone, run tests/clippy/fmt, record shipped changes in `CHANGELOG.md`, remove completed bullets from the roadmap below (keep this file under ~60 lines), and commit.

## Active Roadmap (`v0.2.0` — `v0.1.1` shipped)
- [ ] **Milestone 11 — Everyday CSS & Typography:** `text-decoration`, `white-space`, `overflow-wrap`/`word-break`, `text-indent`, `overflow: hidden` clipping, `opacity`, `visibility: hidden`, `::before`/`::after`, `list-style-*`, `background-image` (gradients + `url()`), `box-shadow`, 2D `transform`.
- [ ] **Milestone 12 — Positioning, Floats & Book Paged Media:** `position: relative | absolute | fixed` + `z-index`, `target-counter(attr(href), page)` + `leader()` (ToC), `float`/`clear`, CSS footnotes (`@footnote` / `float: footnote`).
- [ ] **Milestone 13 — Enterprise PDF & i18n:** PDF/A-2b & PDF/A-3b + embedded file attachments (Factur-X / ZUGFeRD), RTL/BiDi & complex script (`dir="rtl"`, Arabic/Hebrew/CJK) verification, WebP & external `<link rel="stylesheet">`.
- [ ] **Milestone 14 — Ecosystem & Adoption:** Real-world template test suite, WeasyPrint migration guide + benchmarks, interactive GitHub Pages WASM playground.
