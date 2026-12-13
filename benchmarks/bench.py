"""Benchmark & visual-diff harness for Charta vs. WeasyPrint.

Usage:
    python benchmarks/bench.py --engine weasyprint
    python benchmarks/bench.py --engine charta
    python benchmarks/bench.py --engine both --visual-diff
    uv run --with pypdfium2 --with pillow benchmarks/bench.py --engine charta --rasterize
    uv run --with weasyprint --with pypdfium2 --with pillow benchmarks/bench.py --engine both --visual-diff
"""

from __future__ import annotations

import argparse
import importlib.util
import shutil
import subprocess
import sys
import time
import tracemalloc
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CORPUS_DIR = ROOT / "benchmarks" / "corpus"
OUT_DIR = ROOT / "benchmarks" / "out"
DIFF_DIR = OUT_DIR / "diff"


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


def bench_charta_py(html_path: Path, out_pdf: Path, runs: int) -> tuple[float, int]:
    import charta  # type: ignore[import-not-found]

    engine = charta.Engine()
    html_text = html_path.read_text(encoding="utf-8")
    # Warm-up (populates font/worker pools)
    charta.HTML(string=html_text, base_url=html_path.parent).write_pdf(out_pdf, engine=engine)

    timings: list[float] = []
    for _ in range(runs):
        t0 = time.perf_counter()
        charta.HTML(string=html_text, base_url=html_path.parent).write_pdf(out_pdf, engine=engine)
        timings.append((time.perf_counter() - t0) * 1000.0)
    median_ms = sorted(timings)[len(timings) // 2]
    return median_ms, out_pdf.stat().st_size


def bench_charta(html_path: Path, out_pdf: Path, runs: int, charta_bin: Path) -> tuple[float, int]:
    timings: list[float] = []
    for _ in range(runs):
        t0 = time.perf_counter()
        subprocess.run([str(charta_bin), str(html_path), "-o", str(out_pdf)], check=True, capture_output=True)
        timings.append((time.perf_counter() - t0) * 1000.0)
    median_ms = sorted(timings)[len(timings) // 2]
    return median_ms, out_pdf.stat().st_size


def find_chromium_bin() -> Path | None:
    candidates = [
        Path(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"),
        Path(r"C:\Program Files\Microsoft\Edge\Application\msedge.exe"),
        Path(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
        Path(r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe"),
    ]
    for path in candidates:
        if path.exists():
            return path
    for cmd in ("chromium", "chromium-browser", "google-chrome", "msedge"):
        found = shutil.which(cmd)
        if found:
            return Path(found)
    return None


def bench_chromium(html_path: Path, out_pdf: Path, runs: int, browser_bin: Path) -> tuple[float, int]:
    file_url = html_path.resolve().as_uri()
    cmd = [
        str(browser_bin),
        "--headless=new",
        "--disable-gpu",
        "--no-pdf-header-footer",
        f"--print-to-pdf={out_pdf.resolve()}",
        file_url,
    ]
    # Warm-up
    subprocess.run(cmd, check=True, capture_output=True, timeout=60)

    timings: list[float] = []
    for _ in range(runs):
        t0 = time.perf_counter()
        subprocess.run(cmd, check=True, capture_output=True, timeout=60)
        timings.append((time.perf_counter() - t0) * 1000.0)
    median_ms = sorted(timings)[len(timings) // 2]
    return median_ms, out_pdf.stat().st_size


def render_pdf_pages_to_pil(pdf_path: Path, dpi: int = 150, max_pages: int = 3):
    import pypdfium2 as pdfium  # type: ignore[import-not-found]

    doc = pdfium.PdfDocument(str(pdf_path))
    total_pages = len(doc)
    scale = dpi / 72.0
    images = []
    for idx in range(min(total_pages, max_pages)):
        page = doc[idx]
        bitmap = page.render(scale=scale)
        images.append(bitmap.to_pil().convert("RGB"))
    return total_pages, images


def rasterize_charta_previews(fixtures: list[Path], dpi: int = 150) -> None:
    if importlib.util.find_spec("pypdfium2") is None or importlib.util.find_spec("PIL") is None:
        print("note: install `pypdfium2` and `pillow` (e.g. `uv run --with pypdfium2 --with pillow ...`) to rasterize previews.")
        return

    preview_dir = OUT_DIR / "previews"
    preview_dir.mkdir(parents=True, exist_ok=True)
    for fixture in fixtures:
        pdf = OUT_DIR / f"{fixture.stem}.charta.pdf"
        if not pdf.exists():
            continue
        total_pages, imgs = render_pdf_pages_to_pil(pdf, dpi=dpi, max_pages=2)
        for idx, img in enumerate(imgs, start=1):
            out_png = preview_dir / f"{fixture.stem}.page{idx}.png"
            img.save(out_png)
        print(f"rasterized {fixture.stem}: {total_pages} page(s) -> {preview_dir}")


def run_visual_diff(fixtures: list[Path], ref_label: str, ref_suffix: str, dpi: int = 150) -> None:
    if importlib.util.find_spec("pypdfium2") is None or importlib.util.find_spec("PIL") is None:
        print("note: visual diff requires `pypdfium2` and `pillow` (`uv run --with pypdfium2 --with pillow ...`).")
        return

    from PIL import Image, ImageChops  # type: ignore[import-not-found]

    DIFF_DIR.mkdir(parents=True, exist_ok=True)
    print(f"\n### Visual Diff (Charta vs. {ref_label} @ {dpi} DPI)")
    print(f"| Document | Charta Pages | {ref_label} Pages | Page 1 Pixel Match (%) | Mean Abs Diff (0-255) | Diff Image |")
    print("| :--- | ---: | ---: | ---: | ---: | :--- |")

    for fixture in fixtures:
        charta_pdf = OUT_DIR / f"{fixture.stem}.charta.pdf"
        ref_pdf = OUT_DIR / f"{fixture.stem}.{ref_suffix}.pdf"
        if not charta_pdf.exists() or not ref_pdf.exists():
            continue

        c_pages, c_imgs = render_pdf_pages_to_pil(charta_pdf, dpi=dpi, max_pages=1)
        w_pages, w_imgs = render_pdf_pages_to_pil(ref_pdf, dpi=dpi, max_pages=1)
        if not c_imgs or not w_imgs:
            continue

        c_img = c_imgs[0]
        w_img = w_imgs[0]
        width = max(c_img.width, w_img.width)
        height = max(c_img.height, w_img.height)

        c_canvas = Image.new("RGB", (width, height), (255, 255, 255))
        w_canvas = Image.new("RGB", (width, height), (255, 255, 255))
        c_canvas.paste(c_img, (0, 0))
        w_canvas.paste(w_img, (0, 0))

        diff = ImageChops.difference(c_canvas, w_canvas)
        diff_bytes = diff.tobytes()
        total_channels = len(diff_bytes)
        mean_abs = sum(diff_bytes) / total_channels if total_channels else 0.0

        # Percentage of pixels within a 10/255 channel tolerance (accounts for font hinting/antialiasing).
        matching_pixels = 0
        pixel_count = width * height
        for i in range(0, total_channels, 3):
            if diff_bytes[i] <= 10 and diff_bytes[i + 1] <= 10 and diff_bytes[i + 2] <= 10:
                matching_pixels += 1
        match_pct = (matching_pixels / pixel_count) * 100.0 if pixel_count else 100.0

        # Amplified diff heatmap + 3-up side-by-side comparison (Charta | Reference | Amplified Diff).
        amp_diff = diff.point(lambda v: min(255, v * 4))
        panel = Image.new("RGB", (width * 3 + 8, height), (220, 220, 220))
        panel.paste(c_canvas, (0, 0))
        panel.paste(w_canvas, (width + 4, 0))
        panel.paste(amp_diff, (width * 2 + 8, 0))
        diff_out = DIFF_DIR / f"{fixture.stem}.{ref_suffix}.diff.png"
        panel.save(diff_out)

        print(
            f"| {fixture.name} | {c_pages} | {w_pages} | {match_pct:.2f}% | {mean_abs:.2f} | {diff_out.name} |"
        )


def main() -> int:
    parser = argparse.ArgumentParser(description="Benchmark Charta against WeasyPrint and Chromium")
    parser.add_argument(
        "--engine",
        choices=["weasyprint", "charta", "charta-py", "chromium", "both", "all"],
        default="both",
    )
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--visual-diff", action="store_true", help="Compute pixel diff between Charta & reference PDFs")
    parser.add_argument("--rasterize", action="store_true", help="Rasterize Charta PDF previews to PNG")
    parser.add_argument("--dpi", type=int, default=150)
    parser.add_argument(
        "--charta-bin",
        type=Path,
        default=ROOT / "target" / "release" / ("charta.exe" if sys.platform == "win32" else "charta"),
    )
    args = parser.parse_args()

    OUT_DIR.mkdir(parents=True, exist_ok=True)
    fixtures = ensure_generated_fixtures()

    run_wp = args.engine in ("weasyprint", "both", "all")
    run_charta = args.engine in ("charta", "both", "all")
    run_charta_py = args.engine in ("charta-py", "all")
    run_chromium = args.engine in ("chromium", "all")
    chromium_bin = find_chromium_bin() if run_chromium else None

    if run_charta_py and importlib.util.find_spec("charta") is None:
        print("note: `charta` Python wheel is not installed. Build via `uvx maturin build --release`.")
        run_charta_py = False

    if run_wp:
        if importlib.util.find_spec("weasyprint") is None:
            print("note: `weasyprint` is not installed in this Python environment. Install via `uv run --with weasyprint ...`.")
            run_wp = False
        else:
            try:
                import weasyprint  # noqa: F401
            except OSError as exc:
                print(f"note: `weasyprint` could not load native GTK/Pango libraries ({exc}).")
                run_wp = False

    if run_chromium and chromium_bin is None:
        print("note: no Chromium/Edge binary found for headless PDF comparison.")
        run_chromium = False

    if run_charta and not args.charta_bin.exists():
        print(f"note: `{args.charta_bin}` not found. Build first with `cargo build --release -p charta-cli`.")
        run_charta = False

    if not run_wp and not run_charta and not run_charta_py and not run_chromium:
        print("Generated all 5 benchmark fixtures in benchmarks/corpus/. Ready to benchmark once an engine is available.")
        return 0

    print("| Document | Engine | Median (ms) | Output Size |")
    print("| :--- | :--- | ---: | ---: |")
    for fixture in fixtures:
        if run_wp:
            pdf = OUT_DIR / f"{fixture.stem}.weasyprint.pdf"
            ms, _ = bench_weasyprint(fixture, pdf, args.runs)
            print(f"| {fixture.name} | WeasyPrint | {ms:.2f} | {pdf.stat().st_size:,} B |")
        if run_chromium and chromium_bin is not None:
            pdf = OUT_DIR / f"{fixture.stem}.chromium.pdf"
            ms, size = bench_chromium(fixture, pdf, args.runs, chromium_bin)
            print(f"| {fixture.name} | Chromium | {ms:.2f} | {size:,} B |")
        if run_charta:
            pdf = OUT_DIR / f"{fixture.stem}.charta.pdf"
            ms, size = bench_charta(fixture, pdf, args.runs, args.charta_bin)
            print(f"| {fixture.name} | Charta | {ms:.2f} | {size:,} B |")
        if run_charta_py:
            pdf = OUT_DIR / f"{fixture.stem}.charta.pdf"
            ms, size = bench_charta_py(fixture, pdf, args.runs)
            print(f"| {fixture.name} | Charta (PyO3) | {ms:.2f} | {size:,} B |")

    if args.rasterize:
        rasterize_charta_previews(fixtures, dpi=args.dpi)

    if args.visual_diff:
        if run_wp:
            run_visual_diff(fixtures, "WeasyPrint", "weasyprint", dpi=args.dpi)
        if run_chromium:
            run_visual_diff(fixtures, "Chromium", "chromium", dpi=args.dpi)

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
