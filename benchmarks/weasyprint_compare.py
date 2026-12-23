"""Reproducible WeasyPrint vs. Charta migration benchmark suite.

Measures:
  1. Single-document warm latency (median ms across N runs) for Charta (PyO3 reused
     Engine, plus optional CLI) vs. WeasyPrint across `benchmarks/corpus/` and `templates/`.
  2. Byte-for-byte SHA-256 determinism verification across repeated renders.
  3. Batch invoice throughput (`charta.render_batch` Rayon-parallel vs. sequential WeasyPrint).
  4. Peak traced Python heap allocation (`tracemalloc`).

Usage:
    # Run inside a virtualenv containing `charta-pdf` and `weasyprint`:
    python benchmarks/weasyprint_compare.py --runs 5 --batch-size 40

    # Or with uv (after building the local wheel via `uvx maturin build --release`):
    uv run --with weasyprint --with target/wheels/charta_pdf-*.whl \
        python benchmarks/weasyprint_compare.py --runs 5 --batch-size 40 --json benchmarks/out/weasyprint_compare.json
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import platform
import re
import statistics
import subprocess
import sys
import time
import tracemalloc
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CORPUS_DIR = ROOT / "benchmarks" / "corpus"
TEMPLATES_DIR = ROOT / "templates"


def count_pdf_pages(pdf_bytes: bytes) -> int:
    return len(re.findall(rb"/Type\s*/Page(?![a-zA-Z])", pdf_bytes))


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def load_documents(suite: str) -> list[tuple[str, Path]]:
    docs: list[tuple[str, Path]] = []
    if suite in ("corpus", "all"):
        report = CORPUS_DIR / "02_financial_report.html"
        if not report.exists():
            subprocess.run([sys.executable, str(CORPUS_DIR / "02_financial_report_gen.py")], check=True)
        for p in sorted(CORPUS_DIR.glob("*.html")):
            docs.append((f"corpus/{p.name}", p))
    if suite in ("templates", "all") and TEMPLATES_DIR.is_dir():
        for p in sorted(TEMPLATES_DIR.glob("*.html")):
            docs.append((f"templates/{p.name}", p))
    return docs


def measure_charta_py(html_text: str, base_dir: Path, runs: int, engine) -> dict:
    import charta  # type: ignore[import-not-found]

    doc = charta.HTML(string=html_text, base_url=base_dir)
    # Warm-up
    first_pdf = doc.write_pdf(engine=engine)
    first_sha = sha256_bytes(first_pdf)

    # Pure wall-clock timing (no tracemalloc overhead).
    timings: list[float] = []
    deterministic = True
    for _ in range(runs):
        t0 = time.perf_counter()
        pdf = doc.write_pdf(engine=engine)
        timings.append((time.perf_counter() - t0) * 1000.0)
        if sha256_bytes(pdf) != first_sha:
            deterministic = False

    # Measure Python-heap allocation in a separate pass so timing is unaffected.
    tracemalloc.start()
    _ = doc.write_pdf(engine=engine)
    _, peak_py_bytes = tracemalloc.get_traced_memory()
    tracemalloc.stop()

    return {
        "median_ms": round(statistics.median(timings), 2),
        "min_ms": round(min(timings), 2),
        "pages": count_pdf_pages(first_pdf),
        "bytes": len(first_pdf),
        "sha256": first_sha,
        "deterministic": deterministic,
        "peak_py_kib": round(peak_py_bytes / 1024.0, 1),
    }


def measure_weasyprint(html_text: str, base_dir: Path, runs: int) -> dict:
    import weasyprint  # type: ignore[import-not-found]

    # Warm-up (also obtains exact page count even when WeasyPrint compresses PDF object streams).
    rendered = weasyprint.HTML(string=html_text, base_url=str(base_dir)).render()
    wp_pages = len(rendered.pages)
    first_pdf = rendered.write_pdf()
    first_sha = sha256_bytes(first_pdf)

    # Pure wall-clock timing (no tracemalloc overhead).
    timings: list[float] = []
    deterministic = True
    for _ in range(runs):
        t0 = time.perf_counter()
        pdf = weasyprint.HTML(string=html_text, base_url=str(base_dir)).write_pdf()
        timings.append((time.perf_counter() - t0) * 1000.0)
        if sha256_bytes(pdf) != first_sha:
            deterministic = False

    # Measure Python-heap allocation in a separate pass so timing is unaffected.
    tracemalloc.start()
    _ = weasyprint.HTML(string=html_text, base_url=str(base_dir)).write_pdf()
    _, peak_py_bytes = tracemalloc.get_traced_memory()
    tracemalloc.stop()

    return {
        "median_ms": round(statistics.median(timings), 2),
        "min_ms": round(min(timings), 2),
        "pages": wp_pages,
        "bytes": len(first_pdf),
        "sha256": first_sha,
        "deterministic": deterministic,
        "peak_py_kib": round(peak_py_bytes / 1024.0, 1),
    }


def measure_batch_throughput(invoice_path: Path, batch_size: int, has_charta: bool, has_wp: bool) -> dict:
    template = invoice_path.read_text(encoding="utf-8")
    docs = [template.replace("INV-2026-0842", f"INV-2026-{1000 + i:04d}") for i in range(batch_size)]
    result: dict = {"batch_size": batch_size, "document": invoice_path.name}

    if has_charta:
        import charta  # type: ignore[import-not-found]

        engine = charta.Engine()
        # Warm-up
        engine.render_batch(docs[:2])
        t0 = time.perf_counter()
        pdfs = engine.render_batch(docs)
        elapsed_ms = (time.perf_counter() - t0) * 1000.0
        result["charta_batch_ms"] = round(elapsed_ms, 2)
        result["charta_docs_per_sec"] = round(batch_size / (elapsed_ms / 1000.0), 1)
        result["charta_total_bytes"] = sum(len(p) for p in pdfs)

    if has_wp:
        import weasyprint  # type: ignore[import-not-found]

        weasyprint.HTML(string=docs[0], base_url=str(invoice_path.parent)).write_pdf()
        t0 = time.perf_counter()
        pdfs = [weasyprint.HTML(string=d, base_url=str(invoice_path.parent)).write_pdf() for d in docs]
        elapsed_ms = (time.perf_counter() - t0) * 1000.0
        result["weasyprint_batch_ms"] = round(elapsed_ms, 2)
        result["weasyprint_docs_per_sec"] = round(batch_size / (elapsed_ms / 1000.0), 1)
        result["weasyprint_total_bytes"] = sum(len(p) for p in pdfs)

    if has_charta and has_wp and result.get("charta_batch_ms", 0) > 0:
        result["batch_speedup"] = round(result["weasyprint_batch_ms"] / result["charta_batch_ms"], 2)

    return result


def main() -> int:
    parser = argparse.ArgumentParser(description="Head-to-head WeasyPrint vs. Charta Python benchmark")
    parser.add_argument("--suite", choices=["corpus", "templates", "all"], default="all")
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument(
        "--large-runs",
        type=int,
        default=1,
        help="Measured runs for large >100 KiB HTML documents (e.g. 114-page ledger) to keep WeasyPrint runtime reasonable",
    )
    parser.add_argument("--batch-size", type=int, default=40)
    parser.add_argument("--json", type=Path, help="Write JSON results to this path")
    args = parser.parse_args()

    has_charta = importlib.util.find_spec("charta") is not None
    has_wp = False
    if importlib.util.find_spec("weasyprint") is not None:
        try:
            import weasyprint  # noqa: F401

            has_wp = True
        except OSError as exc:
            print(f"warning: weasyprint import failed ({exc})", file=sys.stderr)

    if not has_charta and not has_wp:
        print("ERROR: neither `charta` nor `weasyprint` is installed in this Python environment.", file=sys.stderr)
        return 1

    env_info = {
        "os": f"{platform.system()} {platform.release()} ({platform.machine()})",
        "cpu_count": os.cpu_count(),
        "python": platform.python_version(),
        "runs": args.runs,
        "large_runs": args.large_runs,
    }
    charta_engine = None
    if has_charta:
        import charta  # type: ignore[import-not-found]

        env_info["charta_version"] = charta.__version__
        charta_engine = charta.Engine()
    if has_wp:
        import weasyprint  # type: ignore[import-not-found]

        env_info["weasyprint_version"] = weasyprint.__version__

    docs = load_documents(args.suite)
    rows: list[dict] = []

    print(
        f"### Single-Document Warm Latency (Median of {args.runs} runs; {args.large_runs} run(s) for >100 KiB docs)",
        flush=True,
    )
    if has_charta and has_wp:
        print(
            "| Document | Charta (ms) | WeasyPrint (ms) | Speedup | Charta Py Heap | WeasyPrint Py Heap | Pages (C / W) | Charta Deterministic |",
            flush=True,
        )
        print("| :--- | ---: | ---: | ---: | ---: | ---: | :---: | :---: |", flush=True)
    else:
        print("| Document | Engine | Median (ms) | Pages | Output Size | Py Heap | Deterministic |", flush=True)
        print("| :--- | :--- | ---: | ---: | ---: | ---: | :---: |", flush=True)

    for label, path in docs:
        html_text = path.read_text(encoding="utf-8")
        doc_runs = args.large_runs if len(html_text) > 100_000 else args.runs
        c_res = measure_charta_py(html_text, path.parent, doc_runs, charta_engine) if has_charta else None
        w_res = measure_weasyprint(html_text, path.parent, doc_runs) if has_wp else None
        entry: dict = {"document": label, "runs": doc_runs}
        if c_res:
            entry["charta"] = c_res
        if w_res:
            entry["weasyprint"] = w_res
        if c_res and w_res and c_res["median_ms"] > 0:
            speedup = round(w_res["median_ms"] / c_res["median_ms"], 2)
            entry["speedup"] = speedup
            print(
                f"| `{label}` | {c_res['median_ms']:.2f} | {w_res['median_ms']:.2f} | **{speedup:.2f}x** "
                f"| {c_res['peak_py_kib']:.1f} KiB | {w_res['peak_py_kib']:.1f} KiB "
                f"| {c_res['pages']} / {w_res['pages']} | {'yes' if c_res['deterministic'] else 'no'} |",
                flush=True,
            )
        elif c_res:
            print(
                f"| `{label}` | Charta PyO3 | {c_res['median_ms']:.2f} | {c_res['pages']} | {c_res['bytes']:,} B "
                f"| {c_res['peak_py_kib']:.1f} KiB | {'yes' if c_res['deterministic'] else 'no'} |",
                flush=True,
            )
        elif w_res:
            print(
                f"| `{label}` | WeasyPrint | {w_res['median_ms']:.2f} | {w_res['pages']} | {w_res['bytes']:,} B "
                f"| {w_res['peak_py_kib']:.1f} KiB | {'yes' if w_res['deterministic'] else 'no'} |",
                flush=True,
            )
        rows.append(entry)

    invoice_fixture = TEMPLATES_DIR / "invoice-factur-x.html"
    if not invoice_fixture.exists():
        invoice_fixture = CORPUS_DIR / "01_invoice.html"
    batch = measure_batch_throughput(invoice_fixture, args.batch_size, has_charta, has_wp)

    print(f"\n### Batch Throughput ({batch['batch_size']} x `{batch['document']}`)")
    if has_charta:
        print(f"- **Charta `Engine.render_batch()` (Rayon):** {batch['charta_batch_ms']:.2f} ms ({batch['charta_docs_per_sec']:.1f} docs/sec)")
    if has_wp:
        print(f"- **WeasyPrint sequential loop:** {batch['weasyprint_batch_ms']:.2f} ms ({batch['weasyprint_docs_per_sec']:.1f} docs/sec)")
    if "batch_speedup" in batch:
        print(f"- **Batch Speedup:** **{batch['batch_speedup']:.2f}x**")

    payload = {"environment": env_info, "documents": rows, "batch": batch}
    if args.json is not None:
        args.json.parent.mkdir(parents=True, exist_ok=True)
        args.json.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
        print(f"\nWrote JSON benchmark report to {args.json}")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
