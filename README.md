> [!WARNING]
> **This project has been renamed to [Pagedom](https://github.com/pagedom/pagedom).**
>
> This repository is archived and no longer maintained. All active development, releases, and the live WASM Playground have moved to:
> - **Repository:** https://github.com/pagedom/pagedom
> - **Live WASM Playground:** https://pagedom.github.io/pagedom/
> - **Rust:** `cargo add pagedom` · **CLI:** `cargo install pagedom-cli`
> - **Python:** `pip install pagedom` (`from pagedom import HTML, CSS`)
> - **JavaScript / WASM:** `npm install pagedom`

---

# Charta

[![CI](https://github.com/charta-rs/charta/actions/workflows/ci.yml/badge.svg)](https://github.com/charta-rs/charta/actions/workflows/ci.yml)
[![Playground](https://img.shields.io/badge/WASM%20Playground-Live%20Demo-0f4c81.svg)](https://charta-rs.github.io/charta/)
[![crates.io](https://img.shields.io/crates/v/charta-pdf.svg)](https://crates.io/crates/charta-pdf)
[![docs.rs](https://docs.rs/charta-pdf/badge.svg)](https://docs.rs/charta-pdf)
[![PyPI](https://img.shields.io/pypi/v/charta-pdf.svg)](https://pypi.org/project/charta-pdf/)
[![npm](https://img.shields.io/npm/v/charta-pdf.svg)](https://www.npmjs.com/package/charta-pdf)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](LICENSE-MIT)

**Pure-Rust, fragmentation-first HTML+CSS Paged Media to PDF engine.**

> *Charta* (Latin: sheet, paper, document) is built from the ground up for crisp multi-page documents—invoices, financial reports, contracts, and books—with zero headless browsers or GTK/Pango/Cairo dependencies, byte-for-byte deterministic PDF output, ISO 14289-1 PDF/UA-1 accessibility tagging, ISO 19005 PDF/A-2a/2b/3a/3b (Factur-X) & PDF/A-4/4f/4e archival conformance, opt-in `ResourceLoader`/`url_fetcher` asset resolution, multi-page `Document` slicing/merging/overlay stamping, and strict untrusted-input resource budgets.

**[Try the Live WASM Playground](https://charta-rs.github.io/charta/)** · **[WeasyPrint Migration Guide & Benchmarks](docs/weasyprint-migration.md)** · **[Real-World Templates](templates/README.md)**

## Packages

| Platform | Package | Install |
| :--- | :--- | :--- |
| **Rust (Library)** | [`charta-pdf`](https://crates.io/crates/charta-pdf) | `cargo add charta-pdf` |
| **CLI Binary** | [`charta-cli`](https://crates.io/crates/charta-cli) / [GitHub Releases](https://github.com/charta-rs/charta/releases) | `cargo install charta-cli` |
| **Python (PyO3 `abi3`)** | [`charta-pdf`](https://pypi.org/project/charta-pdf/) | `pip install charta-pdf` |
| **JavaScript / TypeScript (WASM)** | [`charta-pdf`](https://www.npmjs.com/package/charta-pdf) | `npm install charta-pdf` |
| **Universal WASM (`raw-abi`)** | [`charta-wasm-*-raw-abi.wasm`](https://github.com/charta-rs/charta/releases) | Zero-import WASM binary for `wasmtime`, `wazero`, `wasmer` |

## Architecture

```text
HTML + CSS Input
       │
       ▼
1. charta-dom          ──► Flat Arena DOM (Vec<Node>, typed NodeId, iterative depth & node budgets)
       │
       ▼
2. charta-css          ──► Indexed & Rayon-Parallel CSS / @page Paged Media Cascade (var(), calc())
       │
       ▼
3. charta-layout       ──► Fragmentation-First Layout (tables, Flexbox/Grid, media, @font-face, PDF/UA StructTree)
       │
       ▼
4. charta-paint        ──► Rayon-Parallel Per-Page Display List with Semantic & Artifact Tags
       │
       ▼
5. charta-pdf-backend  ──► Pure-Rust Krilla PDF Backend (subset fonts, SVG/PNG/JPEG, links, outlines, PDF/UA-1, XMP)
       │
       ▼
charta-pdf (crates.io / PyPI / npm WASM) + charta-cli (CLI & flamegraphs)
```

## Quick Start

### Rust
```bash
cargo add charta-pdf
```
```rust
use charta_pdf::{Engine, PdfStandard, RenderOptions};

// Fast standard PDF
let pdf_bytes: Vec<u8> = charta_pdf::render("<h1>Invoice #1042</h1><p>Total: $1,250.00</p>")?;

// Accessible PDF/UA-1 (ISO 14289-1) with XMP metadata
let engine = Engine::new();
let opts = RenderOptions {
    pdf_standard: PdfStandard::PdfUa1,
    ..RenderOptions::default()
};
let ua_pdf = engine.render_html_with(
    "<html lang='en'><head><title>Invoice #1042</title></head><body><h1>Invoice #1042</h1></body></html>",
    &opts,
)?;
```

### CLI (PDF/UA-1, Profiling & SVG Flamegraphs)
```bash
# Install from crates.io (or download a prebuilt binary from GitHub Releases)
cargo install charta-cli

# Render with PDF/UA-1 accessibility tagging and interactive SVG flamegraph
charta invoice.html -o invoice.pdf --pdf-ua --profile --flamegraph flame.svg
```

### Python (Drop-In WeasyPrint API via PyO3 `abi3` Wheel)
```bash
pip install charta-pdf
```
```python
from charta import HTML, CSS

pdf_bytes = HTML(string="<h1>Hello Charta</h1>").write_pdf()
HTML("invoice.html").write_pdf(
    "invoice.pdf",
    stylesheets=[CSS(string="@page { size: A4; }")],
    pdf_standard="pdf/ua-1",
    language="en",
)
```

### WebAssembly (Browser, Cloudflare Workers, Deno, Node.js, or Universal WASM)
```bash
npm install charta-pdf
```
```js
import init, { ChartaEngine } from "charta-pdf";

await init();
const engine = new ChartaEngine();
engine.registerFont(
  new Uint8Array(await fetch("/fonts/Inter.woff2").then((r) => r.arrayBuffer())),
);
engine.setPdfStandard("pdf/ua-1");
const pdfBytes = engine.renderHtml(
  "<html lang='en'><head><title>Report</title></head><body><h1>Hello WASM</h1></body></html>",
);
```
- **Bundlers (Vite / Webpack / Cloudflare Workers):** `import { ChartaEngine } from "charta-pdf/bundler";`
- **Node.js (CommonJS):** `const { ChartaEngine } = require("charta-pdf");`
- See [`crates/charta-wasm/README.md`](crates/charta-wasm/README.md) for browser, Cloudflare Worker, and zero-import `raw-abi` examples.

## Guides, Templates & Live Playground

- **[Interactive WASM Playground](https://charta-rs.github.io/charta/):** Edit HTML, extra CSS, and Factur-X XML directly in your browser with zero server round-trips, toggle `PDF/UA-1` / `PDF/A-2b` / `PDF/A-3b`, register custom fonts, and verify 2x SHA-256 determinism locally via `python scripts/build_playground.py`.
- **[WeasyPrint Migration Guide & Benchmarks](docs/weasyprint-migration.md):** Drop-in Python API parity table, CSS Paged Media compatibility matrix, safe remote-asset patterns, and reproducible head-to-head benchmarks (`benchmarks/weasyprint_compare.py`).
- **[Real-World Templates](templates/README.md):** Production HTML+CSS Paged Media templates for Factur-X/PDF/A-3b invoices, multi-page reports (ToC leaders, footnotes, repeating tables, SVG charts), CSS Grid resumes, and RTL/i18n documents.

## Design Pillars

1. **Fragmentation-First Pagination:** Native CSS Fragmentation Level 3 layout rather than slicing an infinite viewport after layout—supporting repeating `<thead>`/`<tfoot>`, rowspan-safe table splits, line-level `orphans`/`widows`, and all 16 `@page` margin boxes.
2. **Cache-Friendly Arenas & Rayon Parallelism:** Flat `Vec`-backed arenas with typed indices (`NodeId`), O(1) sibling indices, lock-free worker font contexts, and deterministic Rayon parallelism across selector matching, tables, margin boxes, painting, and batch rendering.
3. **Deterministic, Accessible & Safe:** `#![forbid(unsafe_code)]` across all 7 core Rust crates, byte-for-byte reproducible PDFs across `x86_64` and `wasm32`, ISO 14289-1 PDF/UA-1 structure trees + XMP metadata, hard resource budgets (`max_pages`, `max_dom_nodes`, `max_nesting_depth`), and fuzzing (`fuzz/` + adversarial stress tests).
4. **Spec-Driven & Measured:** Built-in stage profiler and SVG flamegraphs, multi-page visual-diff, golden baseline checks, and determinism regression benchmarking (`benchmarks/bench.py`).

## Workspace Crates

| Crate | Role |
| :--- | :--- |
| [`charta-dom`](crates/charta-dom) | Flat-arena HTML5 DOM (`html5ever`) with iterative depth & node budgets |
| [`charta-css`](crates/charta-css) | Indexed & parallel CSS Paged Media cascade, `var(--*)`, and dimensional `calc()`/`min()`/`max()`/`clamp()` |
| [`charta-layout`](crates/charta-layout) | Fragmentation-first layout (`parley`, `taffy`), tables, `@font-face` (`wuff`), and PDF/UA `StructTree` |
| [`charta-paint`](crates/charta-paint) | Parallel per-page display list builder with semantic & artifact tags |
| [`charta-pdf-backend`](crates/charta-pdf-backend) | Deterministic `krilla` + `krilla-svg` PDF, links, outlines, XMP, and PDF/UA-1 emitter |
| [`charta-pdf`](crates/charta) | Public Rust facade (`Engine`, `RenderOptions`, `RenderProfile`, `PdfStandard`) |
| [`charta-cli`](crates/charta-cli) | `charta` CLI binary with PDF/UA-1, profiling, and interactive SVG flamegraphs |
| [`charta-py`](crates/charta-py) | PyO3 `abi3-py39` native extension (`charta-pdf` on PyPI, `from charta import HTML`) |
| [`charta-wasm`](crates/charta-wasm) | `wasm32-unknown-unknown` bindings (`charta-pdf` on npm + zero-import `raw-abi`) |

## License

Dual-licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT License](LICENSE-MIT) at your option.
