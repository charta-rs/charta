"""End-to-end WebAssembly VM execution & determinism test for `charta-wasm` (raw-abi).

Executes the real `wasm32-unknown-unknown` binary inside `wasmtime`, registers a real
TrueType font, renders multi-page HTML+CSS Paged Media + var()/calc() + tables + inline SVG,
verifies PDF structure, resource budgets, repeated-call determinism, and (optionally)
cross-architecture byte-for-byte SHA-256 identity with native x86_64 Charta.
"""

from __future__ import annotations

import hashlib
import os
import pathlib
import sys
import time

import wasmtime


ROOT = pathlib.Path(__file__).resolve().parents[3]
WASM_PATH = (
    ROOT
    / "crates"
    / "charta-wasm"
    / "target"
    / "wasm32-unknown-unknown"
    / "release"
    / "charta_wasm.wasm"
)

SAMPLE_HTML = r"""<!DOCTYPE html>
<html>
<head>
  <title>Charta WASM Report</title>
  <style>
    :root {
      --accent: #1d4ed8;
      --gap: 10pt;
      --border: #cbd5e1;
    }
    @page {
      size: A4;
      margin: 20mm 16mm;
      @top-left { content: "Charta WASM Edge Report"; font-size: 8.5pt; color: #475569; }
      @bottom-center { content: "Page " counter(page) " of " counter(pages); font-size: 8.5pt; }
    }
    body { font-family: sans-serif; font-size: 10pt; margin: 0; }
    h1 { color: var(--accent); font-size: 18pt; margin: 0 0 8pt 0; }
    .row { display: flex; gap: var(--gap); margin-bottom: 10pt; }
    .card {
      width: calc(50% - var(--gap) / 2);
      border: 1pt solid var(--border);
      border-radius: 4pt;
      padding: 8pt;
      box-sizing: border-box;
    }
    table { width: 100%; border-collapse: collapse; margin-top: 8pt; }
    th, td { border: 0.5pt solid var(--border); padding: 4pt 6pt; text-align: left; }
    thead th { background: #eff6ff; }
    .page-two { break-before: always; }
  </style>
</head>
<body>
  <h1 id="summary">1. Executive Summary</h1>
  <div class="row">
    <div class="card"><strong>Runtime</strong><br/>wasm32-unknown-unknown</div>
    <div class="card"><strong>Link</strong><br/><a href="#details">Jump to Details</a></div>
  </div>
  <svg width="180" height="44" viewBox="0 0 180 44" xmlns="http://www.w3.org/2000/svg">
    <rect x="0" y="0" width="180" height="44" fill="#0f172a" rx="6" />
    <text x="90" y="27" font-size="13" text-anchor="middle" fill="#ffffff">PURE RUST WASM</text>
  </svg>
  <table>
    <thead><tr><th>Metric</th><th>Value</th></tr></thead>
    <tbody>
      <tr><td>Architecture</td><td>WebAssembly 32-bit</td></tr>
      <tr><td>Determinism</td><td>Byte-for-byte SHA-256</td></tr>
    </tbody>
  </table>
  <section class="page-two">
    <h1 id="details">2. Page Two Details</h1>
    <p>Visit <a href="https://example.com/charta-wasm">Charta WASM Docs</a>.</p>
  </section>
</body>
</html>
"""


def find_system_ttf() -> pathlib.Path:
    candidates = [
        pathlib.Path(r"C:\Windows\Fonts\arial.ttf"),
        pathlib.Path(r"C:\Windows\Fonts\segoeui.ttf"),
        pathlib.Path(r"C:\Windows\Fonts\calibri.ttf"),
        pathlib.Path("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"),
        pathlib.Path("/System/Library/Fonts/Supplemental/Arial.ttf"),
    ]
    for path in candidates:
        if path.exists():
            return path
    raise FileNotFoundError("No TrueType test font found on host system")


def write_bytes(store: wasmtime.Store, exports, data: bytes) -> tuple[int, int]:
    ptr = exports["charta_alloc"](store, len(data))
    mem = exports["memory"]
    mem.write(store, data, ptr)
    return ptr, len(data)


def read_bytes(store: wasmtime.Store, exports, ptr: int, length: int) -> bytes:
    mem = exports["memory"]
    return bytes(mem.read(store, ptr, ptr + length))


def render_in_wasm(store, exports, engine_ptr: int, html: str) -> tuple[bool, bytes, int, int]:
    html_bytes = html.encode("utf-8")
    h_ptr, h_len = write_bytes(store, exports, html_bytes)
    res_ptr = exports["charta_engine_render_html"](store, engine_ptr, h_ptr, h_len)
    exports["charta_free"](store, h_ptr, h_len)

    is_ok = exports["charta_result_is_ok"](store, res_ptr) == 1
    d_ptr = exports["charta_result_data_ptr"](store, res_ptr)
    d_len = exports["charta_result_data_len"](store, res_ptr)
    pages = exports["charta_result_pages"](store, res_ptr)
    dom_nodes = exports["charta_result_dom_nodes"](store, res_ptr)
    payload = read_bytes(store, exports, d_ptr, d_len)
    exports["charta_result_free"](store, res_ptr)
    return is_ok, payload, pages, dom_nodes


def main() -> int:
    if not WASM_PATH.exists():
        print(f"ERROR: WASM binary not found at {WASM_PATH}", file=sys.stderr)
        return 1

    wasm_size = WASM_PATH.stat().st_size
    print(f"Loaded WASM binary: {WASM_PATH.name} ({wasm_size:,} bytes / {wasm_size / (1024 * 1024):.2f} MiB)")

    font_path = find_system_ttf()
    font_bytes = font_path.read_bytes()
    print(f"Using test font: {font_path.name} ({len(font_bytes):,} bytes)")

    engine = wasmtime.Engine()
    module = wasmtime.Module.from_file(engine, str(WASM_PATH))
    imports = list(module.imports)
    assert len(imports) == 0, f"expected zero host imports in raw-abi wasm, got {imports}"
    print("Verified: 0 external host imports (100% pure sandboxed WASM)")

    store = wasmtime.Store(engine)
    instance = wasmtime.Instance(store, module, [])
    exports = instance.exports(store)

    charta_engine = exports["charta_engine_new"](store)
    f_ptr, f_len = write_bytes(store, exports, font_bytes)
    exports["charta_engine_register_font"](store, charta_engine, f_ptr, f_len)
    exports["charta_free"](store, f_ptr, f_len)

    t0 = time.perf_counter()
    ok1, pdf1, pages1, nodes1 = render_in_wasm(store, exports, charta_engine, SAMPLE_HTML)
    cold_ms = (time.perf_counter() - t0) * 1000.0
    assert ok1, f"WASM render 1 failed: {pdf1.decode('utf-8', 'replace')}"

    t1 = time.perf_counter()
    ok2, pdf2, pages2, nodes2 = render_in_wasm(store, exports, charta_engine, SAMPLE_HTML)
    warm_ms = (time.perf_counter() - t1) * 1000.0
    assert ok2, f"WASM render 2 failed: {pdf2.decode('utf-8', 'replace')}"

    assert pdf1.startswith(b"%PDF-1."), "invalid PDF header"
    assert pdf1.endswith(b"%%EOF") or pdf1.endswith(b"%%EOF\n"), "invalid PDF EOF"
    assert pdf1 == pdf2, "WASM PDF output must be byte-for-byte deterministic"
    assert pages1 == 2 and pages2 == 2, f"expected 2 pages, got {pages1}"
    assert nodes1 > 20, f"expected >20 DOM nodes, got {nodes1}"

    lossy = pdf1.decode("latin1")
    assert "/FontDescriptor" in lossy, "missing embedded subsetted font descriptor"
    assert "/Outlines" in lossy, "missing PDF /Outlines bookmarks"
    assert "/Subtype /Link" in lossy or "/Subtype/Link" in lossy, "missing PDF link annotations"
    assert "https://example.com/charta-wasm" in lossy, "missing external URI link"

    sha = hashlib.sha256(pdf1).hexdigest()
    print(
        f"WASM render OK: {pages1} pages, {nodes1} DOM nodes, {len(pdf1):,} bytes, "
        f"cold={cold_ms:.1f} ms, warm={warm_ms:.1f} ms, sha256={sha}"
    )

    # Verify resource limits return a clean error string without trapping WASM.
    exports["charta_engine_set_limits"](store, charta_engine, 5, 10, 32)
    ok_err, err_bytes, _, _ = render_in_wasm(store, exports, charta_engine, SAMPLE_HTML)
    assert not ok_err, "expected DOM node budget error"
    err_msg = err_bytes.decode("utf-8")
    assert "budget" in err_msg.lower() or "limit" in err_msg.lower(), f"unexpected error: {err_msg}"
    print(f"WASM resource budget guard OK: {err_msg}")

    # Optionally save PDF & HTML if requested via CHARTA_WASM_OUT / CHARTA_WASM_HTML_OUT
    # for cross-architecture byte-for-byte comparison.
    out_pdf = os.environ.get("CHARTA_WASM_OUT")
    if out_pdf:
        pathlib.Path(out_pdf).write_bytes(pdf1)
        print(f"Wrote WASM PDF to {out_pdf}")
    out_html = os.environ.get("CHARTA_WASM_HTML_OUT")
    if out_html:
        pathlib.Path(out_html).write_text(SAMPLE_HTML, encoding="utf-8")

    exports["charta_engine_free"](store, charta_engine)
    print("ALL WASM VM CHECKS PASSED!")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
