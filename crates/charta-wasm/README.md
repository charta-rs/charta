# `charta-pdf` (WebAssembly) — Pure-Rust HTML+CSS Paged Media to PDF

Run Charta directly inside **browsers, Cloudflare Workers, Deno, Bun, Node.js, or any standalone WebAssembly runtime** (`wasmtime`, `wazero`, `wasmer`) with zero headless browsers and zero C dependencies.

## Install

```bash
npm install charta-pdf
```

## Quick Start

### Browser / Deno (ESM)
```js
import init, { ChartaEngine } from "charta-pdf";

await init();
const engine = new ChartaEngine();
engine.registerFont(
  new Uint8Array(await fetch("/fonts/Inter-Regular.woff2").then((r) => r.arrayBuffer())),
);
engine.setLimits(100_000, 500, 64);
engine.setPdfStandard("pdf/ua-1"); // "standard" | "tagged" | "pdf/ua-1"

const pdfBytes = engine.renderHtml(
  "<html lang='en'><head><title>Invoice</title></head><body><h1>Invoice #1042</h1></body></html>",
);
```

### Bundlers (Vite, Webpack, Rollup, Wrangler / Cloudflare Workers)
```js
import { ChartaEngine } from "charta-pdf/bundler";

const engine = new ChartaEngine();
engine.registerFont(fontBytes);
const pdfBytes = engine.renderHtml("<h1>Hello from the Edge</h1>");
```

### Node.js (CommonJS)
```js
const fs = require("node:fs");
const { ChartaEngine } = require("charta-pdf");

const engine = new ChartaEngine();
engine.registerFont(fs.readFileSync("/path/to/Inter-Regular.woff2"));
const pdfBytes = engine.renderHtml("<h1>Hello from Node.js</h1>");
fs.writeFileSync("out.pdf", pdfBytes);
```

## API Overview

- `new ChartaEngine()` — Create a reusable, system-font-free PDF engine.
- `engine.registerFont(bytes)` / `engine.registerFontWithFamily(bytes, familyName?)` — Register `.ttf`, `.otf`, `.ttc`, `.woff`, or `.woff2` fonts (decompressed in pure Rust via `wuff`). The first registered font automatically populates empty CSS generic families (`sans-serif`, `serif`, `monospace`, `system-ui`) and is forwarded to inline `<svg><text>` rendering.
- `engine.setDefaultPageSize(widthPt, heightPt)` / `engine.setDefaultMargins(top, right, bottom, left)`
- `engine.setLimits(maxDomNodes, maxPages, maxNestingDepth)` — Enforce hard untrusted-input resource budgets.
- `engine.setPdfStandard("standard" | "tagged" | "pdf/ua-1")` — Enable Tagged PDF or strict ISO 14289-1 PDF/UA-1 + XMP metadata.
- `engine.setMetadata(title?, language?, author?, description?)` — Override PDF/XMP document metadata.
- `engine.renderHtml(html)` → `Uint8Array`
- `engine.renderHtmlWithCss(html, stylesheets)` → `Uint8Array`
- `engine.renderHtmlProfiled(html, stylesheets)` → `WasmRenderResult` (`pdf`, `pages`, `domNodes`, `pdfBytes`, `free()`)
- `render(html)` — One-shot helper (use `@font-face` `data:` URIs for fonts).
- `version()` — Returns the Charta version string.

## Fonts in WebAssembly

WebAssembly sandboxes do not expose host OS fonts. Provide fonts in either of two ways:

1. **Pre-register once per `ChartaEngine`** via `engine.registerFont(bytes)` (`.ttf`, `.otf`, `.ttc`, `.woff`, or `.woff2`).
2. **Inline `@font-face` `data:` URIs** directly inside `<style>` (strictly isolated per document).

## Building from Source (`crates/charta-wasm`)

```bash
# ES module for browsers
wasm-pack build crates/charta-wasm --target web --release

# Bundlers (Vite, Webpack, Rollup, Wrangler / Cloudflare Workers)
wasm-pack build crates/charta-wasm --target bundler --release

# Node.js
wasm-pack build crates/charta-wasm --target nodejs --release

# Universal zero-import raw-abi WASM module (wasmtime, wazero, wasmer)
rustup target add wasm32-unknown-unknown
cargo build --manifest-path crates/charta-wasm/Cargo.toml --target wasm32-unknown-unknown --release --no-default-features --features raw-abi
```

## Examples

- [`examples/browser.html`](examples/browser.html) — Live client-side HTML-to-PDF preview and download.
- [`examples/cloudflare-worker.js`](examples/cloudflare-worker.js) — Edge PDF generation on Cloudflare Workers.
- [`tests/verify_wasm.py`](tests/verify_wasm.py) — End-to-end `wasmtime` execution & determinism suite.
