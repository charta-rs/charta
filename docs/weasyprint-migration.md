# Migrating from WeasyPrint to Charta

Charta ships a **drop-in WeasyPrint-compatible Python API** (`from charta import HTML, CSS`) backed by a pure-Rust, fragmentation-first HTML+CSS Paged Media engine (`charta-pdf` PyO3 `abi3-py39` wheel).

Migrating replaces WeasyPrint's native GTK / Pango / Cairo / GLib / HarfBuzz / GDK-Pixbuf stack with a single self-contained wheel—eliminating container OS package drift while adding deterministic byte-for-byte PDFs, explicit untrusted-HTML budgets, GIL-released parallelism, and built-in PDF/UA-1 & PDF/A-2b/3b (Factur-X) conformance.

---

## 1. Quick Drop-In Swap

### Install

```bash
# Before (also required libpango, libcairo, libgdk-pixbuf, libffi, etc. in Docker)
# pip install weasyprint

# After (zero OS graphics libraries required)
pip install charta-pdf
```

### Code Change

```python
# Before (WeasyPrint)
# from weasyprint import HTML, CSS

# After (Charta)
from charta import HTML, CSS

# Render an HTML string to PDF bytes (e.g. FastAPI / Django / Flask HTTP response)
pdf_bytes = HTML(string="<h1>Invoice #1042</h1><p>Total: €1,250.00</p>").write_pdf()

# Render a file with extra CSS stylesheets directly to disk
HTML("invoice.html").write_pdf(
    "invoice.pdf",
    stylesheets=[CSS(string="@page { size: A4; margin: 18mm; }")],
)
```

### Production Server Pattern (Reuse `Engine` & Parallel Batching)

For web services (FastAPI, Gunicorn, Celery) or high-volume invoice pipelines, instantiate a single `Engine` once per worker process so the font database and Rayon worker pool are reused across requests with the Python GIL released:

```python
from charta import Attachment, Engine, HTML

engine = Engine(max_dom_nodes=100_000, max_pages=500, max_nesting_depth=64)

# Single request (GIL released during Rust parse/layout/paint/PDF emit)
pdf_bytes = HTML(string=invoice_html, base_url="/srv/templates").write_pdf(
    engine=engine,
    pdf_standard="pdf/a-3b",
    creation_date="2026-12-22T10:00:00Z",
    attachments=[Attachment.factur_x(factur_x_xml_bytes)],
)

# High-throughput batch generation across all CPU cores via Rayon
pdfs: list[bytes] = engine.render_batch(
    invoice_html_list,
    pdf_standard="pdf/ua-1",
    language="en",
)
```

---

## 2. Python API Parity Reference

| Feature / Call | WeasyPrint | Charta (`charta-pdf`) | Notes |
| :--- | :--- | :--- | :--- |
| HTML from file path | `HTML("doc.html")` / `HTML(filename=...)` | `HTML("doc.html")` / `HTML(filename=...)` | Drop-in compatible; sets `base_dir` from file parent automatically |
| HTML from string / bytes | `HTML(string=...)` | `HTML(string=...)` | Accepts `str` or `bytes` with `encoding="utf-8"` |
| HTML from file-like object | `HTML(file_obj=...)` | `HTML(file_obj=...)` | Accepts text or binary `IO` objects |
| Relative asset base path | `HTML(..., base_url="/app/assets")` | `HTML(..., base_url="/app/assets")` | Accepts local paths or `file://` URIs; enforces opt-in filesystem isolation |
| Extra stylesheets | `CSS("print.css")` / `CSS(string=...)` | `CSS("print.css")` / `CSS(string=...)` | Also accepts raw CSS strings or `Path` objects inside `stylesheets=[...]` |
| Output to bytes / file / `BytesIO` | `write_pdf()` / `write_pdf("out.pdf")` / `write_pdf(buf)` | `write_pdf()` / `write_pdf("out.pdf")` / `write_pdf(buf)` | Identical overload semantics |
| Archival & accessible PDF profiles | `pdf_variant="pdf/ua-1"`, `"pdf/a-3b"`, ... | `pdf_standard="pdf/ua-1"`, `"pdf/a-2a"`, `"pdf/a-2b"`, `"pdf/a-3a"`, `"pdf/a-3b"`, `"pdf/a-4"`, `"pdf/a-4f"`, `"pdf/a-4e"`, `"tagged"` | Validated natively by `krilla 0.8.2` (`UA1`, `A2_A`/`A2_B`, `A3_A`/`A3_B`, `A4`/`A4F`/`A4E` PDF 2.0) |
| Embedded attachments / Factur-X | `Attachment(...)` + `attachments=[...]` | `Attachment(...)`, `Attachment.factur_x(xml)`, `Attachment.zugferd(xml)` | Also supports declarative `<link rel="attachment">` in HTML |
| Document metadata | HTML `<meta>` / `<title>` | HTML `<meta>` + explicit `title=`, `language=`, `author=`, `description=`, `creation_date=` | Deterministic `creation_date` (or `<meta name="dcterms.created">`) |
| Multi-tenant resource limits | Not built-in | `max_dom_nodes`, `max_pages`, `max_nesting_depth` | Hard budgets prevent untrusted HTML DoS |
| Parallel batch rendering | External multiprocessing | `engine.render_batch(htmls, ...)` | Lock-free Rayon parallelism with GIL released |
| Stage timing & profiling | External profiling | `HTML(...).render_profiled(...)` / `charta --profile --flamegraph` | Microsecond breakdown + interactive SVG flamegraphs |
| Custom `url_fetcher` / in-memory resources | Fetches `http://` & `https://` by default | **Offline-by-default**, with opt-in `resources={...}` and WeasyPrint-compatible `url_fetcher=` callback | SSRF-safe by default; accepts `bytes`, `str`, `dict` (`string`/`file_obj`), or file-like objects |
| Intermediate `Document` object | `doc = HTML(...).render(); doc.pages` | `doc = HTML(...).render()` → `Document` (`pages`, `bookmarks`, `copy(pages=...)`, `overlay(other, background=...)`, `write_pdf()`, `Document.merge(docs)`) | Supports page slicing, reordering, multi-document merging, and background/foreground stamping |

### Handling Remote Assets

Unlike WeasyPrint, Charta **never makes implicit outbound HTTP/HTTPS requests** during rendering—preventing Server-Side Request Forgery (SSRF) when rendering user-supplied templates.

If your WeasyPrint templates reference external images, stylesheets, `@import`, `@font-face` fonts, or `<link rel="attachment">` assets, choose one of four safe opt-in patterns:

1. **In-memory `resources` map (zero GIL overhead):** Pass `resources={"theme.css": css_bytes, "logo.svg": svg_bytes}` to `HTML(...)`, `Engine.render(...)`, or `render(...)` (queried before `base_url` without touching the filesystem or network).
2. **WeasyPrint-compatible `url_fetcher` callback:** Pass `url_fetcher=my_fetcher` to `HTML(...)` or `Engine.render(...)` with your own host allowlist or object-store lookup; return `bytes`, `str`, `{"string": ...}`, `{"file_obj": ...}`, or `None` to fall back.
3. **Local asset directory (`base_url`):** Keep templates, images (PNG/JPEG/WebP/SVG), stylesheets, and fonts on disk and pass `base_url="/path/to/assets"`.
4. **Inline `data:` URIs:** Embed dynamic charts/logos or fonts as `data:image/png;base64,...`, inline `<svg>`, `data:text/css;base64,...`, or `@font-face` `data:` URIs.

---

## 3. CSS Paged Media & Layout Compatibility

| Capability | Status in Charta | Migration Notes |
| :--- | :---: | :--- |
| `@page` size, orientation, margins, `:first`, `:left`, `:right`, `:blank`, named pages | Full | Works directly with WeasyPrint `@page` stylesheets |
| All 16 `@page` margin boxes (`@top-left` .. `@bottom-right-corner`) | Full | Supports `counter(page)`, `counter(pages)`, `string()`, `element()` |
| Running headers/footers (`position: running(...)`, `element()`, `string-set`) | Full | Drop-in compatible |
| Generated ToC (`target-counter()`, `target-counters()`, `target-text()`, `leader()`) | Full | Standard CSS GCPM syntax; emits clickable internal `#id` PDF links |
| CSS GCPM footnotes (`@page { @footnote { ... } }`, `float: footnote`, `::footnote-call`, `::footnote-marker`) | Full | Anchored at page bottom with call/body co-pagination |
| Pagination control (`break-before`, `break-after`, `break-inside: avoid`, `orphans`, `widows`) | Full | Legacy `page-break-*` aliases also supported |
| Tables (`border-collapse`, `colspan`/`rowspan`, repeating `<thead>`/`<tfoot>`, `auto`/`fixed` layout) | Full | Fragmentation-first rowspan-safe splitting |
| Flexbox & CSS Grid (`aspect-ratio` supported) | Full | Backed by `taffy` with `TaffySession` measure caching & pagination support |
| Multi-column layout (`column-count`, `column-width`, `columns`, `column-gap`, `column-rule`, `column-span: all`, `column-fill: auto/balance`) | Full | RTL column order, balanced height search, and cross-page fragmentation |
| Floats (`float: left/right`, `clear: left/right/both`) & Positioning (`relative`, `absolute`, `fixed`, `z-index`) | Full | `position: fixed` repeats across pages with PDF/UA artifact tagging |
| Modern CSS Selectors, `@layer`, `@supports` & Nesting (`:not`, `:is`, `:where`, `:nth-of-type`, `:empty`, `&` nesting) | Full | Exact W3C Selectors 4 specificity & `@layer` normal/`!important` precedence |
| CSS Variables (`--*`, `var()`) & Math (`calc()`, `min()`, `max()`, `clamp()`) | Full | Supports dimensional unit arithmetic |
| CSS Color 4 & Mixing (`hsl()`, `hwb()`, `oklab()`, `oklch()`, `lab()`, `lch()`, `color-mix()`) | Full | Full perceptual space conversions & hue interpolation (`shorter`/`longer`/`increasing`/`decreasing`) |
| Typography (`@font-face` TTF/OTF/TTC/WOFF/WOFF2, `::before`/`::after`, `::first-letter`/`::first-line`, `hyphens`, `font-variant-numeric`, `font-feature-settings`, `font-variation-settings`, `text-shadow`, `word-spacing`, `text-overflow: ellipsis`) | Full | Pure-Rust `parley` + `wuff` + Knuth-Liang hyphenation (`en`, `de`, `fr`, `es`, `it`, `nl`, `pt`) |
| Pre-press & CMYK (`@page { bleed; marks: crop cross; }`, `device-cmyk()`) | Full | Native `/TrimBox`/`/BleedBox`/vector marks & `DeviceCMYK` (auto sRGB fallback in PDF/A) |
| Visual effects (`linear`/`radial`/`conic-gradient`, multi-layer backgrounds, `box-shadow`, `box-decoration-break: clone`, `outline`, `clip-path`, `mix-blend-mode`, `opacity`, `overflow: hidden`, 2D `transform`) | Full | Native PDF blend modes (`multiply`, `screen`, `overlay`, etc.), vector shadings, and clipping |
| Images & Vector Graphics (PNG, JPEG, WebP VP8/VP8L, inline & file SVG, `object-fit`) | Full | Pure-Rust decoders + native vector `krilla-svg` |
| RTL / BiDi & Complex Scripts (`dir="rtl/auto"`, `<bdi>`, `<bdo>`, logical box properties, Arabic/Hebrew/CJK) | Full | Emits PDF `/ViewerPreferences /Direction /R2L` |
| External `<link rel="stylesheet">` & recursive `@import` | Local, `data:`, & `ResourceLoader` | Preserves cascade order, `@media print`, and cycle protection |
| PDF Bookmarks (`/Outlines`) | Full | Automatic from `<h1>`–`<h6>` plus CSS `bookmark-level`/`bookmark-label`/`bookmark-state` and `-weasy-bookmark-*` aliases |
| HTML Form Controls (`<input>`, `<textarea>`, `<select>`, `<progress>`, `<meter>`, `<fieldset>`) | Static print | Crisp print rendering; interactive PDF AcroForms are not supported |

### Key Differences to Check During Migration

1. **`pdf_variant` → `pdf_standard`:** Rename `write_pdf(pdf_variant="pdf/a-3b")` to `write_pdf(pdf_standard="pdf/a-3b")`.
2. **Deterministic Dates for PDF/A:** Under `pdf/a-2a`, `pdf/a-2b`, `pdf/a-3a`, `pdf/a-3b`, and `pdf/a-4*`, pass `creation_date="2026-12-22T10:00:00Z"` or include `<meta name="dcterms.created" content="...">` so generated PDFs remain byte-for-byte deterministic (if omitted, Charta falls back to a deterministic epoch timestamp).
3. **Font Availability Across OSes:** For guaranteed identical rendering across developer laptops, Linux containers, and WebAssembly, register explicit `.ttf`/`.otf`/`.woff2` fonts via `Engine.register_font(...)` or embed `@font-face` rules instead of relying on host OS defaults.
4. **Strict PDF/UA-1 Validation:** When `pdf_standard="pdf/ua-1"` (or `pdf/a-2a` / `pdf/a-3a`) is enabled, Charta enforces ISO 14289-1 requirements (e.g., `<html lang="...">`, non-empty `<title>`, `alt` text on informative images / `<title>` on inline `<svg>`, non-skipped heading hierarchy).

---

## 4. Reproducible Benchmarks

All measurements below were collected on the same machine using [`benchmarks/weasyprint_compare.py`](../benchmarks/weasyprint_compare.py):

- **Environment:** Linux 6.18.65 (`x86_64`), 4 vCPUs (Intel Xeon @ 2.00 GHz), Python 3.12.16
- **Versions:** Charta `0.1.1` (PyO3 release wheel, reused `Engine()`) vs. WeasyPrint `70.0`
- **Methodology:** 1 warm-up render followed by 3 measured wall-clock runs (median reported; 1 measured run for the 416 KiB / 114-page ledger `02_financial_report.html`). Python-heap peak memory (`tracemalloc`) is measured in a **separate pass** after timing so allocation tracing never distorts wall-clock latency.

### Single-Document Warm Latency

| Document | Charta (ms) | WeasyPrint (ms) | Speedup | Charta Py Heap* | WeasyPrint Py Heap* | Pages (C / W) | Charta Deterministic |
| :--- | ---: | ---: | ---: | ---: | ---: | :---: | :---: |
| `corpus/01_invoice.html` | 25.83 | 534.96 | **20.71x** | 29.2 KiB | 10,364.9 KiB | 1 / 1 | yes |
| `corpus/02_financial_report.html` (2,600 rows) | 2,533.89 | 30,303.50 | **11.96x** | 407.5 KiB | 297,536.3 KiB | 114 / 105 | yes |
| `corpus/03_resume_flex.html` | 154.80 | 583.35 | **3.77x** | 28.8 KiB | 11,188.9 KiB | 1 / 1 | yes |
| `corpus/04_contract_paged.html` | 21.28 | 303.02 | **14.24x** | 28.8 KiB | 6,287.9 KiB | 1 / 1 | yes |
| `corpus/05_styled_svg_report.html` | 28.42 | 391.70 | **13.78x** | 29.6 KiB | 9,286.8 KiB | 1 / 1 | yes |
| `templates/invoice-factur-x.html` | 90.94 | 801.27 | **8.81x** | 47.2 KiB | 13,766.4 KiB | 1 / 1 | yes |
| `templates/multipage-report.html` | 140.58 | 1,571.48 | **11.18x** | 69.2 KiB | 18,374.2 KiB | 6 / 6 | yes |
| `templates/resume.html` | 277.55 | 747.74 | **2.69x** | 38.1 KiB | 10,550.2 KiB | 1 / 1 | yes |
| `templates/rtl-i18n-document.html`† | 71.27 | 19,457.86 | **273.02x** | 65.0 KiB | 206,438.1 KiB | 1 / 1 | yes |

\* *`tracemalloc` measures CPython-managed heap allocations. Charta performs DOM parsing, layout, shaping, and PDF emission inside Rust with the GIL detached, keeping Python heap pressure near the size of the returned `bytes` buffer and eliminating CPython GC pauses in worker processes.*  
† *`rtl-i18n-document.html` includes Arabic, Hebrew, and CJK paragraphs; WeasyPrint's Python `fontTools` subsetting of large system CJK `.ttc` font collections dominates its runtime on this fixture.*

> **Note (`v0.4.0` performance pass):** Standalone `charta-cli --runs 3 --profile` release benchmarks on the same 4-vCPU Xeon host (byte-for-byte identical SHA-256 PDFs) measured further major gains from `fontique` script-fallback pre-warming and single-text-item shaping optimization on top of `v0.3.0`'s `TaffySession` cache:
> - `corpus/02_financial_report.html` (114 pages / 2,600 rows): `2,533.89 ms` → **`522.23 ms`** (**4.9x faster** vs. `v0.1.1`; `table sizing` down from `1,788 ms` to `45.6 ms`)
> - `templates/multipage-report.html` (6 pages): `140.58 ms` → **`39.76 ms`** (**3.5x faster**)
> - `templates/invoice-factur-x.html` (1 page): `90.94 ms` → **`15.87 ms`** (**5.7x faster**)
> - `templates/resume.html` (1 page): `277.55 ms` → **`13.23 ms`** (**21.0x faster**)
> - `corpus/01_invoice.html`: `25.83 ms` → **`9.37 ms`** | `corpus/03_resume_flex.html`: `154.80 ms` → **`9.75 ms`**
>
> The head-to-head table above remains pinned to the `0.1.1` vs. WeasyPrint `70.0` run until the next full comparison pass.

### Batch Invoice Throughput (40 × `templates/invoice-factur-x.html`)

| Pipeline | Total Time | Throughput | Speedup |
| :--- | ---: | ---: | ---: |
| **Charta `Engine.render_batch()` (Rayon, 4 vCPUs)** | **4,436.66 ms** | **9.0 docs/sec** | **7.11x** |
| WeasyPrint sequential Python loop | 31,533.49 ms | 1.3 docs/sec | 1.00x |

### Reproduce on Your Own Hardware

```bash
# 1. Build the local release PyO3 wheel (or `pip install charta-pdf`)
uvx maturin build --release --out target/wheels

# 2. Run the head-to-head WeasyPrint vs. Charta benchmark suite
uv run --no-project --with weasyprint --with target/wheels/charta_pdf-*.whl \
  python benchmarks/weasyprint_compare.py --runs 3 --large-runs 1 --batch-size 40 \
  --json benchmarks/out/weasyprint_compare.json

# 3. Optional: generate side-by-side 3-up visual diff sheets (Charta | WeasyPrint | 4x Diff)
cargo build --release -p charta-cli
uv run --with weasyprint --with pypdfium2 --with pillow \
  python benchmarks/bench.py --engine both --suite all --visual-diff --max-pages 3
```

---

## 5. Recommended Cutover Checklist

1. **Swap the import in a staging branch:** Replace `from weasyprint import HTML, CSS` with `from charta import HTML, CSS`.
2. **Audit external URLs:** Verify that any remote `https://` logos, stylesheets, or web fonts are moved to `base_url` local directories, `data:` URIs, or pre-fetched stylesheets.
3. **Run visual diffs on critical templates:** Use `benchmarks/bench.py --engine both --visual-diff` to inspect side-by-side PNG comparisons at 150 DPI.
4. **Lock in golden & determinism checks in CI:** Run `benchmarks/bench.py --engine charta --check-determinism --save-golden` and verify `--check-golden` on every template PR.
5. **Strip native OS graphics packages from your Dockerfile:** Remove `libpango-1.0-0`, `libpangocairo-1.0-0`, `libgdk-pixbuf-2.0-0`, `libcairo2`, and `libffi-dev`, leaving only the minimal fonts you actually use.
