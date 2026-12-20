# Charta

**Pure-Rust, fragmentation-first HTML+CSS Paged Media to PDF engine.**

> *Charta* (Latin: sheet, paper, document) is built from the ground up for crisp multi-page documents—invoices, financial reports, contracts, and books—with zero browser or C dependencies, deterministic PDF output, PDF/UA-1 accessibility tagging, and strict untrusted-input resource budgets.

## Architecture

```text
HTML + CSS Input
       │
       ▼
1. charta-dom     ──► Flat Arena DOM (Vec<Node>, typed NodeId, iterative depth & node budgets)
       │
       ▼
2. charta-css     ──► Indexed & Rayon-Parallel CSS / @page Paged Media Cascade (var(), calc())
       │
       ▼
3. charta-layout  ──► Fragmentation-First Layout (tables, Flexbox/Grid, media, @font-face, PDF/UA StructTree)
       │
       ▼
4. charta-paint   ──► Rayon-Parallel Per-Page Display List with Semantic & Artifact Tags
       │
       ▼
5. charta-pdf-backend ──► Pure-Rust Krilla PDF Backend (subset fonts, SVG/PNG/JPEG, links, outlines, PDF/UA-1, XMP)
       │
       ▼
charta-pdf (Rust crate) + charta-cli (CLI + flamegraphs) + PyO3 Python Wheel + charta-wasm (Browser / Edge / WASM)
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
let ua_pdf = engine.render_html(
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
# or build locally: uvx maturin build --release --out target/wheels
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

### WebAssembly (Browser, Cloudflare Workers, Deno, Node, or Universal WASM)
```bash
npm install charta-pdf
# or build locally: wasm-pack build crates/charta-wasm --target web --release
```
```js
import init, { ChartaEngine } from "charta-pdf";

await init();
const engine = new ChartaEngine();
engine.registerFont(new Uint8Array(await fetch("/fonts/Inter.woff2").then(r => r.arrayBuffer())));
engine.setPdfStandard("pdf/ua-1");
const pdfBytes = engine.renderHtml("<html lang='en'><head><title>Report</title></head><body><h1>Hello WASM</h1></body></html>");
```

## Design Pillars

1. **Fragmentation-First Pagination:** Native CSS Fragmentation Level 3 layout rather than slicing an infinite viewport after layout.
2. **Cache-Friendly Arenas & Rayon Parallelism:** Flat `Vec`-backed arenas with typed indices (`NodeId`), O(1) sibling indices, lock-free worker font contexts, and deterministic Rayon parallelism across selector matching, tables, margin boxes, painting, and batch rendering.
3. **Deterministic, Accessible & Safe:** `#![forbid(unsafe_code)]` across all 7 core Rust crates, byte-for-byte reproducible PDFs across `x86_64` and `wasm32`, ISO 14289-1 PDF/UA-1 structure trees + XMP metadata, hard resource budgets (`max_pages`, `max_dom_nodes`, `max_nesting_depth`), and fuzzing (`fuzz/` + adversarial stress tests).
4. **Spec-Driven & Measured:** Continuous visual-diff, determinism regression checks, flamegraph profiling, and performance benchmarking (`benchmarks/bench.py`).

## Distribution & Release Automation

- **CI (`.github/workflows/ci.yml`):** Cross-platform Rust workspace tests & pedantic Clippy, `--no-default-features` verification, `wasm32` build + `wasmtime` VM determinism tests, Python `abi3` wheel matrix (`3.9`–`3.14`), and corpus determinism/PDF/UA-1 regression suite.
- **Releases (`.github/workflows/release.yml`):** Triggered on `v*` tags (with `workflow_dispatch` dry-run support) to publish:
  - **crates.io:** All 7 workspace crates in topological order (`charta-dom` → `charta-css` → `charta-layout` → `charta-paint` → `charta-pdf-backend` → `charta-pdf` → `charta-cli`).
  - **PyPI:** `charta-pdf` `abi3-py39` wheels for manylinux, musllinux, macOS (`x86_64`/`arm64`), and Windows (`x64`) + sdist via Trusted Publishing.
  - **npm:** Unified `charta-pdf` WASM package (`web`, `bundler`, `nodejs` entrypoints + TypeScript definitions).
  - **GitHub Releases:** Prebuilt `charta` CLI archives for Linux, macOS, and Windows, standalone zero-import `raw-abi` `.wasm`, and `SHA256SUMS.txt`.

## Roadmap

- [x] **Phase 0:** Workspace architecture + 5-document benchmark & visual-diff harness
- [x] **Phase 1:** Walking skeleton (`html5ever` + CSS cascade + `parley` text + pagination + `krilla` PDF)
- [x] **Phase 2:** Real business documents (full HTML tables with repeating `<thead>`/`<tfoot>`, Flexbox/Grid via `taffy`, PNG/JPEG/SVG)
- [x] **Phase 3:** CSS Paged Media mastery (16 `@page` margin boxes, named pages, `running()`, `string-set`, `counter(pages)`, `orphans`/`widows`, links & `/Outlines` bookmarks)
- [x] **Phase 4:** Profiling & SVG flamegraphs, lock-free Rayon parallelism, fuzzing & depth hardening, and PyO3 drop-in Python wheel (`from charta import HTML`)
- [x] **Phase 5a:** Modern CSS & Web Fonts (`@font-face` TTF/OTF/WOFF/WOFF2 + data URIs, CSS custom properties `--*`/`var()`, and `calc()`/`min()`/`max()`/`clamp()`)
- [x] **Phase 5b:** Pure-Rust WebAssembly (`charta-wasm` browser/edge `wasm-bindgen` + zero-import `raw-abi`, ~2.02 MiB gzipped, byte-for-byte SHA-256 identical to native `x86_64`)
- [x] **Phase 5c:** PDF/UA-1 (ISO 14289-1) accessibility tagging, flat-arena `StructTree`, artifact tagging, and XMP metadata across Rust, CLI, Python, and WASM
- [x] **Phase 6 (Release & Distribution):** GitHub Actions CI & release pipelines, crates.io / PyPI / npm / CLI binary distribution, release preflight validator, and multi-page visual-diff & determinism regression harness

## License

Dual-licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT License](LICENSE-MIT) at your option.
