"""End-to-end tests for the Charta PyO3 Python wheel (`from charta import HTML`)."""

from __future__ import annotations

import concurrent.futures
import io
import re
from pathlib import Path

import pytest

from charta import CSS, HTML, ChartaError, Engine, RenderProfile, __version__, render, render_batch

ROOT = Path(__file__).resolve().parents[2]
CORPUS_DIR = ROOT / "benchmarks" / "corpus"


def assert_valid_pdf(data: bytes) -> None:
    assert isinstance(data, bytes)
    assert data.startswith(b"%PDF-1.")
    assert data.endswith(b"%%EOF") or data.endswith(b"%%EOF\n")


def expected_version() -> str:
    pyproject = (ROOT / "pyproject.toml").read_text(encoding="utf-8")
    match = re.search(r'(?m)^version\s*=\s*"([^"]+)"', pyproject)
    assert match is not None, "version not found in pyproject.toml"
    return match.group(1)


def test_version_and_oneshot_render() -> None:
    assert __version__ == expected_version()
    pdf1 = render("<h1>Hello Charta</h1><p>Pure Rust PDF from Python.</p>")
    pdf2 = render("<h1>Hello Charta</h1><p>Pure Rust PDF from Python.</p>")
    assert_valid_pdf(pdf1)
    assert pdf1 == pdf2


def test_weasyprint_dropin_html_write_pdf_modes(tmp_path: Path) -> None:
    html_str = "<h1>Invoice #1042</h1><p>Total: $1,250.00</p>"

    # 1. Return bytes directly
    pdf_bytes = HTML(string=html_str).write_pdf()
    assert_valid_pdf(pdf_bytes)

    # 2. Write to file path
    out_file = tmp_path / "invoice.pdf"
    ret = HTML(string=html_str).write_pdf(out_file)
    assert ret is None
    assert out_file.read_bytes() == pdf_bytes

    # 3. Write to binary file-like BytesIO
    buf = io.BytesIO()
    ret2 = HTML(string=html_str).write_pdf(buf)
    assert ret2 is None
    assert buf.getvalue() == pdf_bytes

    # 4. Construct from filename & file_obj
    src_html = tmp_path / "doc.html"
    src_html.write_text(html_str, encoding="utf-8")
    assert HTML(src_html).write_pdf() == pdf_bytes
    assert HTML(filename=src_html).write_pdf() == pdf_bytes
    assert HTML(file_obj=io.StringIO(html_str)).write_pdf() == pdf_bytes


def test_extra_stylesheets_and_at_page_override(tmp_path: Path) -> None:
    css_file = tmp_path / "print.css"
    css_file.write_text("@page { size: letter landscape; margin: 1in; }", encoding="utf-8")

    pdf = HTML(string="<h1>Landscape Report</h1>").write_pdf(
        stylesheets=[CSS(css_file), CSS(string="h1 { color: #b91c1c; }")]
    )
    assert_valid_pdf(pdf)
    assert b"/MediaBox[0 0 792 612]" in pdf or b"/MediaBox [0 0 792 612]" in pdf


def test_engine_profile_and_flamegraph() -> None:
    engine = Engine()
    pdf, profile = HTML(string="<h1>Profiled</h1><p>Checking flamegraph SVG.</p>").render_profiled(
        engine=engine
    )
    assert_valid_pdf(pdf)
    assert isinstance(profile, RenderProfile)
    assert profile.pages == 1
    assert profile.pdf_bytes == len(pdf)
    assert profile.total_ms >= 0.0
    svg = profile.flamegraph_svg("Python Test Flamegraph")
    assert "<svg" in svg and "Python Test Flamegraph" in svg
    assert "charta;" in profile.folded_stacks()


def test_resource_budgets_raise_charta_error() -> None:
    with pytest.raises(ChartaError, match="DOM node budget exceeded"):
        HTML(string="<div><p>1</p><p>2</p><p>3</p></div>").write_pdf(max_dom_nodes=3)

    with pytest.raises(ChartaError, match="page budget exceeded"):
        HTML(
            string="<style>p { break-before: always; }</style><p>1</p><p>2</p><p>3</p>"
        ).write_pdf(max_pages=2)

    deep = "<div>" * 100 + "<p>deep</p>" + "</div>" * 100
    with pytest.raises(ChartaError, match="nesting depth exceeded"):
        HTML(string=deep).write_pdf(max_nesting_depth=32)


def test_parallel_batch_and_python_threadpool_gil_release() -> None:
    docs = [f"<h1>Doc {i}</h1><p>Parallel payload #{i}</p>" for i in range(16)]
    batch1 = render_batch(docs)
    batch2 = render_batch(docs)
    assert len(batch1) == 16
    assert batch1 == batch2
    for pdf in batch1:
        assert_valid_pdf(pdf)

    engine = Engine()
    with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
        futs = [pool.submit(engine.render, d) for d in docs]
        threaded = [f.result() for f in futs]
    assert threaded == batch1


def test_renders_all_benchmark_corpus_files() -> None:
    fixtures = sorted(CORPUS_DIR.glob("*.html"))
    assert fixtures, "expected benchmark corpus HTML files"
    engine = Engine()
    for path in fixtures:
        pdf = HTML(path).write_pdf(engine=engine)
        assert_valid_pdf(pdf)


def test_modern_css_vars_calc_and_font_face() -> None:
    html = """
    <style>
      :root {
        --page-margin: calc(10mm + 5mm);
        --brand: #1e3a8a;
        --gap: 8pt;
      }
      @page {
        size: A4;
        margin: var(--page-margin);
        @top-left { content: "Modern CSS"; color: var(--brand); }
      }
      @font-face {
        font-family: "MissingFallbackFont";
        src: url("data:font/woff2;base64,invalid") format("woff2");
      }
      .card {
        width: calc(100% - var(--gap) * 2);
        padding: clamp(6pt, 1rem, 14pt);
        border: 1pt solid var(--brand);
        font-family: "MissingFallbackFont", sans-serif;
      }
    </style>
    <div class="card"><h1>Vars + Calc + Font-Face</h1><p>Works in Python wheel.</p></div>
    """
    pdf1 = HTML(string=html).write_pdf()
    pdf2 = HTML(string=html).write_pdf()
    assert_valid_pdf(pdf1)
    assert pdf1 == pdf2


def test_pdf_ua1_and_tagged_metadata() -> None:
    html = """<!DOCTYPE html>
    <html lang="en-US">
      <head>
        <title>Accessible Python Invoice</title>
        <meta name="author" content="Charta Python" />
      </head>
      <body>
        <h1>Invoice #9001</h1>
        <table>
          <thead><tr><th>Item</th><th>Price</th></tr></thead>
          <tbody><tr><td>Engine License</td><td>$499</td></tr></tbody>
        </table>
      </body>
    </html>"""
    pdf1 = HTML(string=html).write_pdf(pdf_standard="pdf/ua-1")
    pdf2 = HTML(string=html).write_pdf(pdf_standard="ua1")
    assert_valid_pdf(pdf1)
    assert pdf1 == pdf2
    assert b"pdfuaid:part>1</pdfuaid:part" in pdf1
    assert b"/StructTreeRoot" in pdf1
    assert b"/DisplayDocTitle true" in pdf1
    assert b"Accessible Python Invoice" in pdf1

    # Missing title in PDF/UA-1 raises ChartaError; override fixes it.
    with pytest.raises(ChartaError, match="title"):
        HTML(string="<p>No title</p>").write_pdf(pdf_standard="pdf/ua-1")

    pdf_override = HTML(string="<p>No title</p>").write_pdf(
        pdf_standard="pdf/ua-1",
        title="Override Title",
        language="en",
        author="QA Bot",
    )
    assert_valid_pdf(pdf_override)
    assert b"Override Title" in pdf_override

    with pytest.raises(ValueError, match="unsupported pdf_standard"):
        HTML(string="<p>Bad mode</p>").write_pdf(pdf_standard="pdf-x-99")


def test_document_render_copy_merge_and_enterprise_pdf_standards(tmp_path: Path) -> None:
    from charta import Attachment, Document, render_document

    html_a = """<!DOCTYPE html>
    <html lang="en">
      <head>
        <title>Doc A</title>
        <style>@page { size: A4; } .p2 { break-before: page; }</style>
      </head>
      <body>
        <h1>Cover</h1>
        <div class="p2"><h2>Details</h2><p>Second page.</p></div>
      </body>
    </html>"""
    html_b = """<!DOCTYPE html>
    <html lang="en">
      <head><title>Doc B</title><style>@page { size: letter landscape; }</style></head>
      <body><h1>Appendix</h1></body>
    </html>"""

    engine = Engine()
    doc_a = engine.render_document(html_a, pdf_standard="pdf/a-2a")
    doc_html = HTML(string=html_a).render(pdf_standard="pdf/a-2a")
    doc_mod = render_document(html_b, pdf_standard="pdf/a-3b")

    assert isinstance(doc_a, Document)
    assert isinstance(doc_html, Document)
    assert isinstance(doc_mod, Document)
    assert doc_a.page_count == 2
    assert len(doc_a.pages) == 2
    assert doc_a.pdf_standard == "pdf/a-2a"
    assert doc_a.metadata["title"] == "Doc A"
    assert doc_a.to_pdf() == doc_html.write_pdf()

    # Copy/reorder using both Page object and integer index.
    copied = doc_a.copy([doc_a.pages[1], 0])
    assert isinstance(copied, Document)
    assert copied.page_count == 2
    out_path = tmp_path / "copied.pdf"
    copied.write_pdf(out_path)
    assert out_path.read_bytes() == copied.to_pdf()

    # Merge Engine.render_document() result with render_document() result seamlessly.
    merged = Document.merge([doc_a, doc_mod])
    assert merged.page_count == 3
    assert merged.pdf_standard == "pdf/a-3a"
    assert_valid_pdf(merged.write_pdf())

    # PDF/A-3a with Factur-X attachment and PDF/A-4 (PDF 2.0).
    fx_xml = b'<rsm:CrossIndustryInvoice xmlns:rsm="urn:factur-x"/>'
    pdf_a3a = HTML(string=html_a).write_pdf(
        pdf_standard="pdf/a-3a",
        attachments=[Attachment.factur_x(fx_xml)],
    )
    assert_valid_pdf(pdf_a3a)
    assert b"pdfaid:part>3</pdfaid:part" in pdf_a3a
    assert b"pdfaid:conformance>A</pdfaid:conformance" in pdf_a3a

    pdf_a4 = HTML(string=html_a).write_pdf(pdf_standard="pdf/a-4")
    assert pdf_a4.startswith(b"%PDF-2.0")
    assert pdf_a4.endswith(b"%%EOF") or pdf_a4.endswith(b"%%EOF\n")
    assert b"pdfaid:part>4</pdfaid:part" in pdf_a4


def test_resources_url_fetcher_and_document_overlay() -> None:
    html = """<!DOCTYPE html>
    <html lang="en">
      <head>
        <title>Resources &amp; Overlay Test</title>
        <link rel="stylesheet" href="https://assets.example.test/brand.css" />
        <style>@page { size: 300pt 200pt; margin: 20pt; } .p2 { break-before: page; }</style>
      </head>
      <body>
        <h1>Page One</h1>
        <img src="https://assets.example.test/badge.svg" alt="Badge" width="32" height="16" />
        <h1 class="p2">Page Two</h1>
      </body>
    </html>"""

    svg_bytes = (
        b'<svg xmlns="http://www.w3.org/2000/svg" width="32" height="16" viewBox="0 0 32 16">'
        b'<title>Badge</title><rect width="32" height="16" fill="#0f4c81"/></svg>'
    )
    css_text = "h1 { color: oklch(45% 0.16 250); }"

    # 1. Static in-memory resources map
    pdf_offline = HTML(string=html).write_pdf()
    pdf_res = HTML(
        string=html,
        resources={
            "https://assets.example.test/brand.css": css_text,
            "https://assets.example.test/badge.svg": svg_bytes,
        },
    ).write_pdf()
    assert_valid_pdf(pdf_res)
    assert pdf_res != pdf_offline

    # 2. WeasyPrint-compatible url_fetcher returning dict("string") and dict("file_obj")
    seen_urls: list[str] = []

    def fetcher(url: str) -> object:
        seen_urls.append(url)
        if url.endswith("brand.css"):
            return {"string": css_text, "mime_type": "text/css"}
        if url.endswith("badge.svg"):
            return {"file_obj": io.BytesIO(svg_bytes), "mime_type": "image/svg+xml"}
        return None

    pdf_fetched = HTML(string=html, url_fetcher=fetcher).write_pdf()
    assert_valid_pdf(pdf_fetched)
    assert pdf_fetched == pdf_res
    assert any(u.endswith("brand.css") for u in seen_urls)
    assert any(u.endswith("badge.svg") for u in seen_urls)

    # Non-callable url_fetcher raises TypeError
    with pytest.raises(TypeError):
        HTML(string="<h1>Bad</h1>", url_fetcher="not-callable").write_pdf()  # type: ignore[arg-type]

    # 3. Document.overlay (background letterhead + foreground watermark)
    base_doc = HTML(string=html, resources={"https://assets.example.test/brand.css": css_text, "https://assets.example.test/badge.svg": svg_bytes}).render(pdf_standard="pdf/ua-1")
    bg_doc = HTML(string="<html><body><div style='color:#ccc'>LETTERHEAD</div></body></html>").render()
    wm_doc = HTML(string="<html><body><div style='opacity:0.2'>DRAFT</div></body></html>").render()

    stamped = base_doc.overlay(bg_doc, background=True).overlay(wm_doc, background=False)
    assert stamped.page_count == 2
    stamped_pdf = stamped.write_pdf()
    assert_valid_pdf(stamped_pdf)
    assert stamped_pdf != base_doc.write_pdf()


