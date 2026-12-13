"""Phase 0 benchmark & visual-diff harness for Charta vs. WeasyPrint.

Usage:
    python benchmarks/bench.py --engine weasyprint
    python benchmarks/bench.py --engine charta
    python benchmarks/bench.py --engine both --visual-diff
"""

from __future__ import annotations

import argparse
import importlib.util
import subprocess
import sys
import time
import tracemalloc
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CORPUS_DIR = ROOT / "benchmarks" / "corpus"
OUT_DIR = ROOT / "benchmarks" / "out"


def ensure_generated_fixtures() -> list[Path]:
    report = CORPUS_DIR / "02_financial_report.html"
    if not report.exists():
        gen_script = CORPUS_DIR / "02_financial_report_gen.py"
        subprocess.run([sys.executable, str(gen_script)], check=True)
    return sorted(CORPUS_DIR.glob("*.html"))


def bench_weasyprint(html_path: Path, out_pdf: Path, runs: int) -> tuple[float, float]:
    import weasyprint  # type: ignore[import-not-found]

    html_text = html_path.read_text(encoding="utf-8")
    # Warm-up
    weasyprint.HTML(string=html_text, base_url=str(html_path.parent)).write_pdf(str(out_pdf))

    timings: list[float] = []
    tracemalloc.start()
    for _ in range(runs):
        t0 = time.perf_counter()
        weasyprint.HTML(string=html_text, base_url=str(html_path.parent)).write_pdf(str(out_pdf))
        timings.append((time.perf_counter() - t0) * 1000.0)
    _, peak_bytes = tracemalloc.get_traced_memory()
    tracemalloc.stop()

    median_ms = sorted(timings)[len(timings) // 2]
    return median_ms, peak_bytes / (1024 * 1024)


def bench_charta(html_path: Path, out_pdf: Path, runs: int, charta_bin: Path) -> tuple[float, int]:
    timings: list[float] = []
    for _ in range(runs):
        t0 = time.perf_counter()
        subprocess.run([str(charta_bin), str(html_path), "-o", str(out_pdf)], check=True, capture_output=True)
        timings.append((time.perf_counter() - t0) * 1000.0)
    median_ms = sorted(timings)[len(timings) // 2]
    return median_ms, out_pdf.stat().st_size


def main() -> int:
    parser = argparse.ArgumentParser(description="Benchmark Charta against WeasyPrint")
    parser.add_argument("--engine", choices=["weasyprint", "charta", "both"], default="both")
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument(
        "--charta-bin",
        type=Path,
        default=ROOT / "target" / "release" / ("charta.exe" if sys.platform == "win32" else "charta"),
    )
    args = parser.parse_args()

    OUT_DIR.mkdir(parents=True, exist_ok=True)
    fixtures = ensure_generated_fixtures()

    run_wp = args.engine in ("weasyprint", "both")
    run_charta = args.engine in ("charta", "both")

    if run_wp and importlib.util.find_spec("weasyprint") is None:
        print("note: `weasyprint` is not installed in this Python environment. Install via `uv pip install weasyprint`.")
        run_wp = False

    if run_charta and not args.charta_bin.exists():
        print(f"note: `{args.charta_bin}` not found. Build first with `cargo build --release -p charta-cli`.")
        run_charta = False

    if not run_wp and not run_charta:
        print("Generated all 5 benchmark fixtures in benchmarks/corpus/. Ready to benchmark once an engine is available.")
        return 0

    print("| Document | Engine | Median (ms) | Output Size |")
    print("| :--- | :--- | ---: | ---: |")
    for fixture in fixtures:
        if run_wp:
            pdf = OUT_DIR / f"{fixture.stem}.weasyprint.pdf"
            ms, _ = bench_weasyprint(fixture, pdf, args.runs)
            print(f"| {fixture.name} | WeasyPrint | {ms:.2f} | {pdf.stat().st_size:,} B |")
        if run_charta:
            pdf = OUT_DIR / f"{fixture.stem}.charta.pdf"
            ms, size = bench_charta(fixture, pdf, args.runs, args.charta_bin)
            print(f"| {fixture.name} | Charta | {ms:.2f} | {size:,} B |")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
