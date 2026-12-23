"""Build the static GitHub Pages WebAssembly playground for Charta.

Assembles a self-contained static site in `--out` (default: `dist/playground`):
  - `index.html`, `styles.css`, `app.js`, `presets.js` from `playground/`
  - `templates/` copied from root `templates/` (single source of truth)
  - `pkg/` built via `wasm-pack build crates/charta-wasm --target web --release`
  - `fonts/` bundled open-source TrueType fonts (DejaVu family) + `manifest.json`
  - `.nojekyll` for GitHub Pages static serving

Usage:
    python scripts/build_playground.py
    python scripts/build_playground.py --out dist/playground
    python scripts/build_playground.py --wasm-pkg crates/charta-wasm/pkg --out dist/playground
"""

from __future__ import annotations

import argparse
import json
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PLAYGROUND_SRC = ROOT / "playground"
TEMPLATES_SRC = ROOT / "templates"
WASM_CRATE = ROOT / "crates" / "charta-wasm"

# Candidate paths for open-source DejaVu fonts across Linux/macOS/Windows CI runners.
FONT_CANDIDATES: list[tuple[str, list[str]]] = [
    (
        "DejaVu Sans",
        [
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
            "/opt/homebrew/share/fonts/DejaVuSans.ttf",
        ],
    ),
    (
        "DejaVu Sans Bold",
        [
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
            "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf",
            "/opt/homebrew/share/fonts/DejaVuSans-Bold.ttf",
        ],
    ),
    (
        "DejaVu Serif",
        [
            "/usr/share/fonts/truetype/dejavu/DejaVuSerif.ttf",
            "/usr/share/fonts/TTF/DejaVuSerif.ttf",
            "/opt/homebrew/share/fonts/DejaVuSerif.ttf",
        ],
    ),
    (
        "DejaVu Sans Mono",
        [
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
            "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
            "/opt/homebrew/share/fonts/DejaVuSansMono.ttf",
        ],
    ),
]


def build_wasm_pkg(pkg_out: Path, no_opt: bool = False) -> None:
    wasm_pack = shutil.which("wasm-pack")
    if wasm_pack is None:
        raise RuntimeError(
            "`wasm-pack` was not found on PATH. Install it from https://rustwasm.github.io/wasm-pack/installer/ "
            "or pass `--wasm-pkg <dir>` with an existing `wasm-pack --target web` build."
        )
    cmd = [
        wasm_pack,
        "build",
        str(WASM_CRATE),
        "--target",
        "web",
        "--release",
        "--out-dir",
        str(pkg_out.resolve()),
    ]
    if no_opt:
        cmd.append("--no-opt")
    print("Running:", " ".join(cmd))
    subprocess.run(cmd, cwd=ROOT, check=True)


def copy_wasm_pkg(src: Path, dst: Path) -> None:
    if dst.exists():
        shutil.rmtree(dst)
    dst.mkdir(parents=True, exist_ok=True)
    for item in src.iterdir():
        if item.name in {".gitignore", "package.json", "README.md", "LICENSE-MIT", "LICENSE-APACHE"}:
            continue
        target = dst / item.name
        if item.is_dir():
            shutil.copytree(item, target)
        else:
            shutil.copy2(item, target)


def bundle_fonts(fonts_dst: Path, extra_font_dirs: list[Path]) -> list[dict[str, str]]:
    fonts_dst.mkdir(parents=True, exist_ok=True)
    bundled: list[dict[str, str]] = []

    for label, candidates in FONT_CANDIDATES:
        found: Path | None = None
        for raw in candidates:
            p = Path(raw)
            if p.is_file():
                found = p
                break
        if found is None:
            for extra_dir in extra_font_dirs:
                for raw in candidates:
                    alt = extra_dir / Path(raw).name
                    if alt.is_file():
                        found = alt
                        break
                if found is not None:
                    break
        if found is not None:
            shutil.copy2(found, fonts_dst / found.name)
            bundled.append(
                {
                    "label": label,
                    "file": found.name,
                    "url": f"./fonts/{found.name}",
                }
            )

    (fonts_dst / "manifest.json").write_text(json.dumps({"fonts": bundled}, indent=2) + "\n", encoding="utf-8")
    return bundled


def main() -> int:
    parser = argparse.ArgumentParser(description="Build the Charta GitHub Pages WASM playground")
    parser.add_argument(
        "--out",
        type=Path,
        default=ROOT / "dist" / "playground",
        help="Output static site directory (default: dist/playground)",
    )
    parser.add_argument(
        "--wasm-pkg",
        type=Path,
        help="Reuse an existing `wasm-pack --target web` directory instead of running wasm-pack",
    )
    parser.add_argument(
        "--no-opt",
        action="store_true",
        help="Pass --no-opt to wasm-pack (skips binaryen wasm-opt post-processing)",
    )
    parser.add_argument(
        "--font-dir",
        type=Path,
        action="append",
        default=[],
        help="Additional directory to search for DejaVu TrueType fonts",
    )
    args = parser.parse_args()

    out_dir: Path = args.out
    if out_dir.exists():
        shutil.rmtree(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    # 1. Copy static playground frontend files.
    for src_file in PLAYGROUND_SRC.iterdir():
        if src_file.is_file():
            shutil.copy2(src_file, out_dir / src_file.name)

    # 2. Copy real-world templates (single source of truth) and emit a single JSON bundle
    #    for zero-latency preset switching in browsers.
    templates_dst = out_dir / "templates"
    templates_dst.mkdir(parents=True, exist_ok=True)
    template_bundle: dict[str, str] = {}
    for tpl in sorted(TEMPLATES_SRC.iterdir()):
        if tpl.is_file() and tpl.suffix in {".html", ".xml"}:
            shutil.copy2(tpl, templates_dst / tpl.name)
            template_bundle[f"./templates/{tpl.name}"] = tpl.read_text(encoding="utf-8")
    (templates_dst / "bundle.json").write_text(
        json.dumps(template_bundle, ensure_ascii=False) + "\n",
        encoding="utf-8",
    )

    # 3. Build or copy charta-wasm web package.
    pkg_dst = out_dir / "pkg"
    if args.wasm_pkg is not None:
        copy_wasm_pkg(args.wasm_pkg, pkg_dst)
    else:
        build_wasm_pkg(pkg_dst, no_opt=args.no_opt)
        for junk in (".gitignore", "package.json", "README.md"):
            junk_path = pkg_dst / junk
            if junk_path.exists():
                junk_path.unlink()

    # 4. Bundle open-source TrueType fonts so WASM renders rich Latin/Arabic/Hebrew out-of-the-box.
    bundled_fonts = bundle_fonts(out_dir / "fonts", args.font_dir)
    if not bundled_fonts:
        print(
            "WARNING: No DejaVu TrueType fonts found to bundle in playground/fonts/. "
            "Install `fonts-dejavu-core` (Linux) or pass `--font-dir` so default presets render text.",
            file=sys.stderr,
        )

    # 5. Prevent GitHub Pages Jekyll processing.
    (out_dir / ".nojekyll").write_text("", encoding="utf-8")

    wasm_files = list(pkg_dst.glob("*.wasm"))
    wasm_kb = wasm_files[0].stat().st_size / 1024.0 if wasm_files else 0.0
    print(
        f"Built Charta WASM playground at {out_dir} "
        f"(wasm: {wasm_kb:.1f} KiB, fonts: {len(bundled_fonts)}, templates: {len(list(templates_dst.iterdir()))})"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
