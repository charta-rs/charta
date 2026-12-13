# `charta-wasm` — Pure-Rust HTML+CSS Paged Media to PDF in WebAssembly

Run Charta directly inside **browsers, Cloudflare Workers, Deno, Bun, Node.js, or any standalone WebAssembly runtime** (`wasmtime`, `wazero`, `wasmer`) with zero headless browsers and zero C dependencies.

## Features

- **`js` (default):** Ergonomic JS/TS bindings via `wasm-bindgen` (`ChartaEngine`, `WasmRenderResult`, `render`, `version`).
- **`raw-abi`:** Zero-import linear-memory C-style ABI (`charta_alloc`, `charta_engine_new`, `charta_engine_register_font`, `charta_engine_render_html`, ...) for universal WASM hosts without a JS glue layer.

## Building

### Browser / Edge (`wasm-pack`)
```bash
# ES module for browsers
wasm-pack build crates/charta-wasm --target web --release

# Bundlers (Vite, Webpack, Rollup, Wrangler / Cloudflare Workers)
wasm-pack build crates/charta-wasm --target bundler --release

# Node.js
wasm-pack build crates/charta-wasm --target nodejs --release
```

### Raw `cargo` (`wasm32-unknown-unknown`)
```bash
rustup target add wasm32-unknown-unknown

# JS/wasm-bindgen target
cargo build --manifest-path crates/charta-wasm/Cargo.toml --target wasm32-unknown-unknown --release

# Universal zero-import raw-abi WASM module
cargo build --manifest-path crates/charta-wasm/Cargo.toml --target wasm32-unknown-unknown --release --no-default-features --features raw-abi
```

## Fonts in WebAssembly

WebAssembly sandboxes do not expose host OS fonts. Provide fonts in either of two ways:

1. **Pre-register once per `ChartaEngine`** (`.ttf`, `.otf`, `.ttc`, `.woff`, or `.woff2` — decompressed in pure Rust via `wuff`):
   ```js
   const engine = new ChartaEngine();
   engine.registerFont(new Uint8Array(await fetch("/fonts/Inter-Regular.woff2").then(r => r.arrayBuffer())));
   ```
   The first registered font automatically populates empty CSS generic families (`sans-serif`, `serif`, `monospace`, `system-ui`) and is forwarded to inline `<svg><text>` rendering.
2. **Inline `@font-face` `data:` URIs** directly inside `<style>` (strictly isolated per document).

## Examples

- [`examples/browser.html`](examples/browser.html) — Live client-side HTML-to-PDF preview and download.
- [`examples/cloudflare-worker.js`](examples/cloudflare-worker.js) — Edge PDF generation on Cloudflare Workers.
- [`tests/verify_wasm.py`](tests/verify_wasm.py) — End-to-end `wasmtime` execution & determinism suite.
