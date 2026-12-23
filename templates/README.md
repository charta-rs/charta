# Charta Real-World Templates

Production-ready HTML + CSS Paged Media templates verified in Charta's end-to-end integration test suite (`crates/charta/tests/real_world_templates.rs`) and shipped as live presets in the interactive WebAssembly playground.

| Template | Features Exercised | Conformance Profiles |
| :--- | :--- | :--- |
| [`invoice-factur-x.html`](invoice-factur-x.html) + [`invoice-factur-x.xml`](invoice-factur-x.xml) | `@page` running footers, Flexbox header, inline SVG logo, repeating `<thead>`, right-aligned currency columns, `break-inside: avoid` totals, `<link rel="attachment">` Factur-X EN 16931 XML | Standard, PDF/UA-1, PDF/A-3b (Factur-X) |
| [`multipage-report.html`](multipage-report.html) | Named `@page cover`, `string-set` running headers, generated ToC with `leader('.')` & `target-counter(attr(href), page)`, CSS GCPM footnotes (`@footnote`, `float: footnote`), floated pull-quote + `clear: both`, multi-page table with repeating `<thead>`/`<tfoot>`, inline SVG bar & line charts | Standard, PDF/UA-1, PDF/A-2b |
| [`resume.html`](resume.html) | CSS Grid two-column layout (`162pt 1fr`), Flexbox header & skill chips, `break-inside: avoid` job cards, semantic `<h1>`–`<h3>` & `<ul>` hierarchy | Standard, PDF/UA-1, PDF/A-2b |
| [`rtl-i18n-document.html`](rtl-i18n-document.html) | Primary Arabic RTL (`dir="rtl" lang="ar"`), logical CSS box properties (`margin-inline-start`, `border-inline-start`), `text-align: start/end`, RTL Flexbox, RTL outside list markers, RTL table column flow, `<bdi>` BiDi isolation, Hebrew RTL, CJK (`zh-CN`/`ja`/`ko`) line wrapping, `/ViewerPreferences /Direction /R2L` | Standard, PDF/UA-1, PDF/A-2b |

## Rendering with the CLI

```bash
# Commercial invoice as PDF/A-3b with Factur-X XML attached
charta templates/invoice-factur-x.html -o invoice.pdf --pdf-a3b

# Multi-page report as accessible PDF/UA-1
charta templates/multipage-report.html -o report.pdf --pdf-ua

# Modern resume as archival PDF/A-2b
charta templates/resume.html -o resume.pdf --pdf-a2b

# Multilingual RTL/i18n notice
charta templates/rtl-i18n-document.html -o rtl-notice.pdf --pdf-ua
```

## Rendering with Python

```python
from pathlib import Path
from charta import Attachment, HTML

# Factur-X / PDF/A-3b invoice (auto-loads <link rel="attachment"> via base_url, or pass explicit Attachment)
HTML("templates/invoice-factur-x.html").write_pdf(
    "invoice.pdf",
    pdf_standard="pdf/a-3b",
)

# Multi-page report with PDF/UA-1 accessibility tagging
HTML("templates/multipage-report.html").write_pdf(
    "report.pdf",
    pdf_standard="pdf/ua-1",
)
```
