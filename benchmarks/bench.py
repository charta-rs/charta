"""Benchmark, determinism, and multi-page visual-diff regression harness for Charta.

Usage:
    python benchmarks/bench.py --engine weasyprint
    python benchmarks/bench.py --engine charta
    python benchmarks/bench.py --engine charta --check-determinism --pdf-ua
    python benchmarks/bench.py --engine both --visual-diff --max-pages 3
    python benchmarks/bench.py --engine charta --save-golden benchmarks/golden
    python benchmarks/bench.py --engine charta --check-golden benchmarks/golden --min-match 99.5
    uv run --with pypdfium2 --with pillow benchmarks/bench.py --engine charta --rasterize
    uv run --with weasyprint --with pypdfium2 --with pillow benchmarks/bench.py --engine both --visual-diff
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import re
import shutil
import subprocess
import sys
import time
import tracemalloc
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CORPUS_DIR = ROOT / "benchmarks" / "corpus"
TEMPLATES_DIR = ROOT / "templates"
OUT_DIR = ROOT / "benchmarks" / "out"
DIFF_DIR = OUT_DIR / "diff"


def ensure_generated_fixtures(suite: str = "corpus") -> list[Path]:
    fixtures: list[Path] = []
    if suite in ("corpus", "all"):
        report = CORPUS_DIR / "02_financial_report.html"
        if not report.exists():
            gen_script = CORPUS_DIR / "02_financial_report_gen.py"
            subprocess.run([sys.executable, str(gen_script)], check=True)
        fixtures.extend(sorted(CORPUS_DIR.glob("*.html")))
    if suite in ("templates", "all") and TEMPLATES_DIR.is_dir():
        fixtures.extend(sorted(TEMPLATES_DIR.glob("*.html")))
    return fixtures


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def count_pdf_pages_fast(pdf_bytes: bytes) -> int:
    """Count PDF pages without external dependencies (falls back when pypdfium2 is unavailable)."""
    # Count `/Type /Page` dictionaries (excluding `/Type /Pages`).
    return len(re.findall(rb"/Type\s*/Page(?![a-zA-Z])", pdf_bytes))


def verify_pdf_invariants(pdf_path: Path, pdf_ua: bool) -> tuple[bool, int, list[str]]:
    raw = pdf_path.read_bytes()
    errors: list[str] = []
    if not raw.startswith(b"%PDF-1."):
        errors.append("missing %PDF-1.x header")
    if b"%%EOF" not in raw[-64:]:
        errors.append("missing %%EOF trailer")

    pages = count_pdf_pages_fast(raw)
    if pages < 1:
        errors.append("PDF has 0 pages")

    if pdf_ua:
        for marker in (b"/StructTreeRoot", b"/MarkInfo", b"pdfuaid:part"):
            if marker not in raw:
                errors.append(f"PDF/UA-1 marker missing: {marker.decode('ascii')}")

    return len(errors) == 0, pages, errors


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


def bench_charta_py(
    html_path: Path,
    out_pdf: Path,
    runs: int,
    pdf_ua: bool = False,
) -> tuple[float, int, str, bool]:
    import charta  # type: ignore[import-not-found]

    engine = charta.Engine()
    html_text = html_path.read_text(encoding="utf-8")
    kwargs = {"engine": engine}
    if pdf_ua:
        kwargs["pdf_standard"] = "pdf/ua-1"
    # Warm-up (populates font/worker pools)
    charta.HTML(string=html_text, base_url=html_path.parent).write_pdf(out_pdf, **kwargs)
    first_sha = sha256_file(out_pdf)

    timings: list[float] = []
    deterministic = True
    for _ in range(runs):
        t0 = time.perf_counter()
        charta.HTML(string=html_text, base_url=html_path.parent).write_pdf(out_pdf, **kwargs)
        timings.append((time.perf_counter() - t0) * 1000.0)
        if sha256_file(out_pdf) != first_sha:
            deterministic = False
    median_ms = sorted(timings)[len(timings) // 2]
    return median_ms, out_pdf.stat().st_size, first_sha, deterministic


def bench_charta(
    html_path: Path,
    out_pdf: Path,
    runs: int,
    charta_bin: Path,
    pdf_ua: bool = False,
    check_determinism: bool = False,
) -> tuple[float, int, str, bool]:
    cmd = [str(charta_bin), str(html_path), "-o", str(out_pdf)]
    if pdf_ua:
        cmd.append("--pdf-ua")

    effective_runs = max(runs, 2) if check_determinism else runs
    timings: list[float] = []
    first_sha: str | None = None
    deterministic = True

    for _ in range(effective_runs):
        t0 = time.perf_counter()
        subprocess.run(cmd, check=True, capture_output=True)
        timings.append((time.perf_counter() - t0) * 1000.0)
        cur_sha = sha256_file(out_pdf)
        if first_sha is None:
            first_sha = cur_sha
        elif cur_sha != first_sha:
            deterministic = False

    median_ms = sorted(timings)[len(timings) // 2]
    return median_ms, out_pdf.stat().st_size, first_sha or "", deterministic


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


def has_raster_deps() -> bool:
    return importlib.util.find_spec("pypdfium2") is not None and importlib.util.find_spec("PIL") is not None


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


def compare_pil_pages(c_img, w_img, diff_out: Path | None = None) -> tuple[float, float]:
    """Compare two RGB PIL images; optionally save a 3-up (Charta | Reference | 4x Diff) sheet."""
    from PIL import Image, ImageChops  # type: ignore[import-not-found]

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

    if diff_out is not None:
        amp_diff = diff.point(lambda v: min(255, v * 4))
        panel = Image.new("RGB", (width * 3 + 8, height), (220, 220, 220))
        panel.paste(c_canvas, (0, 0))
        panel.paste(w_canvas, (width + 4, 0))
        panel.paste(amp_diff, (width * 2 + 8, 0))
        diff_out.parent.mkdir(parents=True, exist_ok=True)
        panel.save(diff_out)

    return match_pct, mean_abs


def rasterize_charta_previews(fixtures: list[Path], dpi: int = 150, max_pages: int = 2) -> None:
    if not has_raster_deps():
        print("note: install `pypdfium2` and `pillow` (e.g. `uv run --with pypdfium2 --with pillow ...`) to rasterize previews.")
        return

    preview_dir = OUT_DIR / "previews"
    preview_dir.mkdir(parents=True, exist_ok=True)
    for fixture in fixtures:
        pdf = OUT_DIR / f"{fixture.stem}.charta.pdf"
        if not pdf.exists():
            continue
        total_pages, imgs = render_pdf_pages_to_pil(pdf, dpi=dpi, max_pages=max_pages)
        for idx, img in enumerate(imgs, start=1):
            out_png = preview_dir / f"{fixture.stem}.page{idx}.png"
            img.save(out_png)
        print(f"rasterized {fixture.stem}: {total_pages} page(s) -> {preview_dir}")


def run_visual_diff(
    fixtures: list[Path],
    ref_label: str,
    ref_suffix: str,
    dpi: int = 150,
    max_pages: int = 3,
) -> list[dict]:
    if not has_raster_deps():
        print("note: visual diff requires `pypdfium2` and `pillow` (`uv run --with pypdfium2 --with pillow ...`).")
        return []

    DIFF_DIR.mkdir(parents=True, exist_ok=True)
    print(f"\n### Visual Diff (Charta vs. {ref_label} @ {dpi} DPI, up to {max_pages} page(s))")
    print(
        f"| Document | Charta Pages | {ref_label} Pages | Compared | Min Match (%) | Mean Match (%) | Max Mean Diff | Diff Sheet |"
    )
    print("| :--- | ---: | ---: | ---: | ---: | ---: | ---: | :--- |")

    results: list[dict] = []
    for fixture in fixtures:
        charta_pdf = OUT_DIR / f"{fixture.stem}.charta.pdf"
        ref_pdf = OUT_DIR / f"{fixture.stem}.{ref_suffix}.pdf"
        if not charta_pdf.exists() or not ref_pdf.exists():
            continue

        c_pages, c_imgs = render_pdf_pages_to_pil(charta_pdf, dpi=dpi, max_pages=max_pages)
        w_pages, w_imgs = render_pdf_pages_to_pil(ref_pdf, dpi=dpi, max_pages=max_pages)
        compared = min(len(c_imgs), len(w_imgs))
        if compared == 0:
            continue

        page_matches: list[float] = []
        page_diffs: list[float] = []
        first_diff_name = ""
        for idx in range(compared):
            diff_out = DIFF_DIR / f"{fixture.stem}.{ref_suffix}.p{idx + 1}.diff.png"
            if idx == 0:
                first_diff_name = diff_out.name
            match_pct, mean_abs = compare_pil_pages(c_imgs[idx], w_imgs[idx], diff_out=diff_out)
            page_matches.append(match_pct)
            page_diffs.append(mean_abs)

        min_match = min(page_matches)
        mean_match = sum(page_matches) / len(page_matches)
        max_mean_diff = max(page_diffs)
        print(
            f"| {fixture.name} | {c_pages} | {w_pages} | {compared} | {min_match:.2f}% | {mean_match:.2f}% | {max_mean_diff:.2f} | {first_diff_name} |"
        )
        results.append(
            {
                "document": fixture.name,
                "reference": ref_label,
                "charta_pages": c_pages,
                "ref_pages": w_pages,
                "compared_pages": compared,
                "min_match_pct": round(min_match, 3),
                "mean_match_pct": round(mean_match, 3),
                "max_mean_abs_diff": round(max_mean_diff, 3),
            }
        )
    return results


def save_golden_baseline(fixtures: list[Path], golden_dir: Path, dpi: int, max_pages: int) -> None:
    golden_dir.mkdir(parents=True, exist_ok=True)
    manifest: dict[str, dict] = {}
    can_raster = has_raster_deps()

    for fixture in fixtures:
        pdf = OUT_DIR / f"{fixture.stem}.charta.pdf"
        if not pdf.exists():
            continue
        dst_pdf = golden_dir / f"{fixture.stem}.pdf"
        shutil.copy2(pdf, dst_pdf)

        entry: dict = {
            "sha256": sha256_file(pdf),
            "bytes": pdf.stat().st_size,
            "pages": count_pdf_pages_fast(pdf.read_bytes()),
        }
        if can_raster:
            total_pages, imgs = render_pdf_pages_to_pil(pdf, dpi=dpi, max_pages=max_pages)
            entry["pages"] = total_pages
            entry["dpi"] = dpi
            entry["rendered_pages"] = len(imgs)
            for idx, img in enumerate(imgs, start=1):
                img.save(golden_dir / f"{fixture.stem}.p{idx}.png")
        manifest[fixture.name] = entry

    (golden_dir / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print(f"Saved golden baseline for {len(manifest)} document(s) to {golden_dir}")


def check_golden_baseline(
    fixtures: list[Path],
    golden_dir: Path,
    dpi: int,
    max_pages: int,
    min_match: float,
    max_mean_diff: float,
) -> tuple[bool, list[dict]]:
    manifest_path = golden_dir / "manifest.json"
    if not manifest_path.is_file():
        print(f"ERROR: golden manifest not found at {manifest_path}", file=sys.stderr)
        return False, []

    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    can_raster = has_raster_deps()
    all_ok = True
    results: list[dict] = []

    print(f"\n### Golden Regression Check ({golden_dir})")
    print("| Document | Pages | SHA Match | Min Match (%) | Max Mean Diff | Status |")
    print("| :--- | :---: | :---: | ---: | ---: | :---: |")

    for fixture in fixtures:
        expected = manifest.get(fixture.name)
        if expected is None:
            continue
        cur_pdf = OUT_DIR / f"{fixture.stem}.charta.pdf"
        if not cur_pdf.exists():
            print(f"| {fixture.name} | - | no | - | - | FAIL (missing PDF) |")
            all_ok = False
            continue

        cur_sha = sha256_file(cur_pdf)
        cur_pages = count_pdf_pages_fast(cur_pdf.read_bytes())
        sha_match = cur_sha == expected.get("sha256")
        pages_ok = cur_pages == expected.get("pages")

        min_m = 100.0
        max_d = 0.0
        visual_ok = True

        if not sha_match and can_raster:
            from PIL import Image  # type: ignore[import-not-found]

            cur_total, cur_imgs = render_pdf_pages_to_pil(cur_pdf, dpi=dpi, max_pages=max_pages)
            cur_pages = cur_total
            pages_ok = cur_pages == expected.get("pages")

            golden_pdf = golden_dir / f"{fixture.stem}.pdf"
            ref_imgs = []
            for idx in range(1, min(cur_total, max_pages) + 1):
                png_path = golden_dir / f"{fixture.stem}.p{idx}.png"
                if png_path.is_file():
                    ref_imgs.append(Image.open(png_path).convert("RGB"))
            if not ref_imgs and golden_pdf.is_file():
                _, ref_imgs = render_pdf_pages_to_pil(golden_pdf, dpi=dpi, max_pages=max_pages)

            for idx, (c_img, r_img) in enumerate(zip(cur_imgs, ref_imgs), start=1):
                diff_out = DIFF_DIR / f"{fixture.stem}.golden.p{idx}.diff.png"
                m_pct, m_diff = compare_pil_pages(c_img, r_img, diff_out=None)
                if m_pct < min_match or m_diff > max_mean_diff:
                    compare_pil_pages(c_img, r_img, diff_out=diff_out)
                    visual_ok = False
                min_m = min(min_m, m_pct)
                max_d = max(max_d, m_diff)

        doc_ok = pages_ok and (sha_match or (can_raster and visual_ok))
        if not doc_ok:
            all_ok = False
        status = "PASS" if doc_ok else "FAIL"
        print(
            f"| {fixture.name} | {cur_pages}/{expected.get('pages')} | {'yes' if sha_match else 'no'} | {min_m:.2f}% | {max_d:.2f} | {status} |"
        )
        results.append(
            {
                "document": fixture.name,
                "pages": cur_pages,
                "expected_pages": expected.get("pages"),
                "sha_match": sha_match,
                "min_match_pct": round(min_m, 3),
                "max_mean_abs_diff": round(max_d, 3),
                "ok": doc_ok,
            }
        )

    return all_ok, results


def main() -> int:
    parser = argparse.ArgumentParser(description="Benchmark & visual-diff regression harness for Charta")
    parser.add_argument(
        "--engine",
        choices=["weasyprint", "charta", "charta-py", "chromium", "both", "all"],
        default="both",
    )
    parser.add_argument(
        "--suite",
        choices=["corpus", "templates", "all"],
        default="corpus",
        help="Document set to benchmark: benchmarks/corpus (default), templates/, or both",
    )
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--pdf-ua", action="store_true", help="Render Charta PDFs with ISO 14289-1 PDF/UA-1 tagging")
    parser.add_argument(
        "--check-determinism",
        action="store_true",
        help="Verify 2x byte-for-byte SHA-256 identity and PDF/UA invariants across every fixture",
    )
    parser.add_argument("--visual-diff", action="store_true", help="Compute multi-page pixel diff between Charta & reference PDFs")
    parser.add_argument("--rasterize", action="store_true", help="Rasterize Charta PDF previews to PNG")
    parser.add_argument("--dpi", type=int, default=150)
    parser.add_argument("--max-pages", type=int, default=3, help="Max pages per document for visual diff / golden checks")
    parser.add_argument("--save-golden", type=Path, help="Save Charta PDFs and golden manifest/PNGs to this directory")
    parser.add_argument("--check-golden", type=Path, help="Compare Charta output against a saved golden baseline directory")
    parser.add_argument("--min-match", type=float, default=99.5, help="Minimum pixel match %% for --check-golden")
    parser.add_argument("--max-mean-diff", type=float, default=1.0, help="Max mean channel diff (0-255) for --check-golden")
    parser.add_argument("--json-report", type=Path, help="Write structured benchmark/regression JSON report to this path")
    parser.add_argument(
        "--charta-bin",
        type=Path,
        default=ROOT / "target" / "release" / ("charta.exe" if sys.platform == "win32" else "charta"),
    )
    args = parser.parse_args()

    OUT_DIR.mkdir(parents=True, exist_ok=True)
    fixtures = ensure_generated_fixtures(args.suite)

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
        if args.check_determinism or args.check_golden:
            return 1
        run_charta = False

    if not run_wp and not run_charta and not run_charta_py and not run_chromium:
        print("Generated all 5 benchmark fixtures in benchmarks/corpus/. Ready to benchmark once an engine is available.")
        return 0

    report: dict = {
        "pdf_ua": args.pdf_ua,
        "runs": args.runs,
        "benchmarks": [],
        "visual_diff": [],
        "golden": [],
        "determinism_ok": True,
    }
    exit_code = 0

    print("| Document | Engine | Median (ms) | Pages | Output Size | SHA-256 (12) |")
    print("| :--- | :--- | ---: | ---: | ---: | :--- |")
    for fixture in fixtures:
        if run_wp:
            pdf = OUT_DIR / f"{fixture.stem}.weasyprint.pdf"
            ms, _ = bench_weasyprint(fixture, pdf, args.runs)
            pages = count_pdf_pages_fast(pdf.read_bytes())
            sha = sha256_file(pdf)
            print(f"| {fixture.name} | WeasyPrint | {ms:.2f} | {pages} | {pdf.stat().st_size:,} B | `{sha[:12]}` |")
        if run_chromium and chromium_bin is not None:
            pdf = OUT_DIR / f"{fixture.stem}.chromium.pdf"
            ms, size = bench_chromium(fixture, pdf, args.runs, chromium_bin)
            pages = count_pdf_pages_fast(pdf.read_bytes())
            sha = sha256_file(pdf)
            print(f"| {fixture.name} | Chromium | {ms:.2f} | {pages} | {size:,} B | `{sha[:12]}` |")
        if run_charta:
            pdf = OUT_DIR / f"{fixture.stem}.charta.pdf"
            ms, size, sha, det = bench_charta(
                fixture,
                pdf,
                args.runs,
                args.charta_bin,
                pdf_ua=args.pdf_ua,
                check_determinism=args.check_determinism,
            )
            inv_ok, pages, errs = verify_pdf_invariants(pdf, pdf_ua=args.pdf_ua)
            label = "Charta (PDF/UA-1)" if args.pdf_ua else "Charta"
            print(f"| {fixture.name} | {label} | {ms:.2f} | {pages} | {size:,} B | `{sha[:12]}` |")
            report["benchmarks"].append(
                {
                    "document": fixture.name,
                    "engine": label,
                    "median_ms": round(ms, 3),
                    "pages": pages,
                    "bytes": size,
                    "sha256": sha,
                    "deterministic": det,
                    "invariants_ok": inv_ok,
                    "errors": errs,
                }
            )
            if args.check_determinism and (not det or not inv_ok):
                report["determinism_ok"] = False
                exit_code = 1
                print(f"ERROR: {fixture.name} failed checks (deterministic={det}, errors={errs})", file=sys.stderr)
        if run_charta_py:
            pdf = OUT_DIR / f"{fixture.stem}.charta.pdf"
            ms, size, sha, det = bench_charta_py(fixture, pdf, args.runs, pdf_ua=args.pdf_ua)
            inv_ok, pages, errs = verify_pdf_invariants(pdf, pdf_ua=args.pdf_ua)
            label = "Charta PyO3 (PDF/UA-1)" if args.pdf_ua else "Charta (PyO3)"
            print(f"| {fixture.name} | {label} | {ms:.2f} | {pages} | {size:,} B | `{sha[:12]}` |")
            report["benchmarks"].append(
                {
                    "document": fixture.name,
                    "engine": label,
                    "median_ms": round(ms, 3),
                    "pages": pages,
                    "bytes": size,
                    "sha256": sha,
                    "deterministic": det,
                    "invariants_ok": inv_ok,
                    "errors": errs,
                }
            )
            if args.check_determinism and (not det or not inv_ok):
                report["determinism_ok"] = False
                exit_code = 1
                print(f"ERROR: {fixture.name} (PyO3) failed checks (deterministic={det}, errors={errs})", file=sys.stderr)

    if args.rasterize:
        rasterize_charta_previews(fixtures, dpi=args.dpi, max_pages=min(args.max_pages, 2))

    if args.visual_diff:
        if run_wp:
            report["visual_diff"].extend(
                run_visual_diff(fixtures, "WeasyPrint", "weasyprint", dpi=args.dpi, max_pages=args.max_pages)
            )
        if run_chromium:
            report["visual_diff"].extend(
                run_visual_diff(fixtures, "Chromium", "chromium", dpi=args.dpi, max_pages=args.max_pages)
            )

    if args.save_golden is not None:
        save_golden_baseline(fixtures, args.save_golden, dpi=args.dpi, max_pages=args.max_pages)

    if args.check_golden is not None:
        golden_ok, golden_results = check_golden_baseline(
            fixtures,
            args.check_golden,
            dpi=args.dpi,
            max_pages=args.max_pages,
            min_match=args.min_match,
            max_mean_diff=args.max_mean_diff,
        )
        report["golden"] = golden_results
        if not golden_ok:
            exit_code = 1

    if args.json_report is not None:
        args.json_report.parent.mkdir(parents=True, exist_ok=True)
        args.json_report.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(f"\nWrote JSON report to {args.json_report}")

    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
