# Charta

**Pure-Rust, fragmentation-first HTML+CSS Paged Media to PDF engine.**

> *Charta* (Latin: sheet, paper, document) is built from the ground up for crisp multi-page documents—invoices, financial reports, contracts, and books—with zero browser or C dependencies, deterministic PDF output, and strict untrusted-input resource budgets.

## Architecture

```text
HTML + CSS Input
       │
       ▼
1. charta-dom     ──► Flat Arena DOM (Vec<Node>, typed NodeId, iterative depth & node budgets)
       │
       ▼
2. charta-css     ──► Indexed & Rayon-Parallel CSS / @page Paged Media Cascade
       │
       ▼
3. charta-layout  ──► Fragmentation-First Layout Engine (tables, Flexbox/Grid, media, 16 @page margin boxes)
       │
       ▼
4. charta-paint   ──► Rayon-Parallel Per-Page Display List
       │
       ▼
5. charta-pdf     ──► Pure-Rust Krilla PDF Backend (subset fonts, vectors, SVG/PNG/JPEG, links, outlines)
       │
       ▼
charta (Rust crate) + charta-cli (CLI + flamegraphs) + PyO3 Python Wheel + charta-wasm (Browser / Edge / WASM)
```

## Quick Start

### Rust
```rust
let pdf_bytes: Vec<u8> = charta::render("<h1>Invoice #1042</h1><p>Total: $1,250.00</p>")?;
```

### CLI (with Profiling & SVG Flamegraphs)
```bash
cargo run --release -p charta-cli -- invoice.html -o invoice.pdf --profile --flamegraph flame.svg
```

### Python (Drop-In WeasyPrint API via PyO3 `abi3` Wheel)
```bash
uvx maturin build --release --out target/wheels
```
```python
from charta import HTML, CSS

pdf_bytes = HTML(string="<h1>Hello Charta</h1>").write_pdf()
HTML("invoice.html").write_pdf("invoice.pdf", stylesheets=[CSS(string="@page { size: A4; }")])
```

### WebAssembly (Browser, Cloudflare Workers, Deno, Node, or Universal WASM)
```bash
wasm-pack build crates/charta-wasm --target web --release
```
```js
import init, { ChartaEngine } from "./pkg/charta_wasm.js";

await init();
const engine = new ChartaEngine();
engine.registerFont(new Uint8Array(await fetch("/fonts/Inter.woff2").then(r => r.arrayBuffer())));
const pdfBytes = engine.renderHtml("<h1>Hello from WASM</h1>");
```

## Design Pillars

1. **Fragmentation-First Pagination:** Native CSS Fragmentation Level 3 layout rather than slicing an infinite viewport after layout.
2. **Cache-Friendly Arenas & Rayon Parallelism:** Flat `Vec`-backed arenas with typed indices (`NodeId`), O(1) sibling indices, lock-free worker font contexts, and deterministic Rayon parallelism across selector matching, tables, margin boxes, painting, and batch rendering.
3. **Deterministic & Safe:** `#![forbid(unsafe_code)]` across all core Rust crates, byte-for-byte reproducible PDFs, hard resource budgets (`max_pages`, `max_dom_nodes`, `max_nesting_depth`), and fuzzing (`fuzz/` + adversarial stress tests).
4. **Spec-Driven & Measured:** Continuous visual-diff, flamegraph profiling, and performance benchmarking (`benchmarks/bench.py`).

## Roadmap

- [x] **Phase 0:** Workspace architecture + 5-document benchmark & visual-diff harness
- [x] **Phase 1:** Walking skeleton (`html5ever` + CSS cascade + `parley` text + pagination + `krilla` PDF)
- [x] **Phase 2:** Real business documents (full HTML tables with repeating `<thead>`/`<tfoot>`, Flexbox/Grid via `taffy`, PNG/JPEG/SVG)
- [x] **Phase 3:** CSS Paged Media mastery (16 `@page` margin boxes, named pages, `running()`, `string-set`, `counter(pages)`, `orphans`/`widows`, links & `/Outlines` bookmarks)
- [x] **Phase 4:** Profiling & SVG flamegraphs, lock-free Rayon parallelism, fuzzing & depth hardening, and PyO3 drop-in Python wheel (`from charta import HTML`)
- [x] **Phase 5a:** Modern CSS & Web Fonts (`@font-face` TTF/OTF/WOFF/WOFF2 + data URIs, CSS custom properties `--*`/`var()`, and `calc()`/`min()`/`max()`/`clamp()`)
- [x] **Phase 5b:** Pure-Rust WebAssembly (`charta-wasm` browser/edge `wasm-bindgen` + zero-import `raw-abi`, ~2.02 MiB gzipped, byte-for-byte SHA-256 identical to native `x86_64`)
