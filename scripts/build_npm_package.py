"""Assemble a unified multi-target npm package for `charta-wasm`.

Expects three `wasm-pack build` directories (web, bundler, nodejs) and produces
a single npm-publishable directory with:
  - `web/`      ES module + explicit `init()` for browsers & Deno
  - `bundler/`  Bundler target for Vite, Webpack, Rollup, Wrangler / Cloudflare Workers
  - `nodejs/`   CommonJS target for Node.js
  - `package.json` with conditional `exports` (`browser`, `node`, `import`, `require`, `types`)
  - `README.md`, `LICENSE-MIT`, `LICENSE-APACHE`

Usage:
    python scripts/build_npm_package.py --web pkg-web --bundler pkg-bundler --nodejs pkg-nodejs --out dist/npm
"""

from __future__ import annotations

import argparse
import json
import shutil
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def copy_target_dir(src: Path, dst: Path) -> None:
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


def main() -> int:
    parser = argparse.ArgumentParser(description="Assemble unified multi-target charta-wasm npm package")
    parser.add_argument("--web", type=Path, required=True, help="wasm-pack --target web output dir")
    parser.add_argument("--bundler", type=Path, required=True, help="wasm-pack --target bundler output dir")
    parser.add_argument("--nodejs", type=Path, required=True, help="wasm-pack --target nodejs output dir")
    parser.add_argument("--out", type=Path, required=True, help="Destination npm package directory")
    parser.add_argument("--name", default="charta-wasm", help="npm package name")
    args = parser.parse_args()

    with (ROOT / "crates" / "charta-wasm" / "Cargo.toml").open("rb") as fh:
        wasm_cargo = tomllib.load(fh)["package"]

    version = wasm_cargo["version"]
    description = wasm_cargo["description"]
    repository = wasm_cargo["repository"]
    homepage = wasm_cargo.get("homepage", repository)

    out_dir: Path = args.out
    if out_dir.exists():
        shutil.rmtree(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    copy_target_dir(args.web, out_dir / "web")
    copy_target_dir(args.bundler, out_dir / "bundler")
    copy_target_dir(args.nodejs, out_dir / "nodejs")

    # Mark sub-package module systems explicitly for Node.js ESM/CJS resolution.
    (out_dir / "web" / "package.json").write_text(json.dumps({"type": "module"}, indent=2) + "\n", encoding="utf-8")
    (out_dir / "bundler" / "package.json").write_text(json.dumps({"type": "module"}, indent=2) + "\n", encoding="utf-8")
    (out_dir / "nodejs" / "package.json").write_text(json.dumps({"type": "commonjs"}, indent=2) + "\n", encoding="utf-8")

    shutil.copy2(ROOT / "crates" / "charta-wasm" / "README.md", out_dir / "README.md")
    shutil.copy2(ROOT / "LICENSE-MIT", out_dir / "LICENSE-MIT")
    shutil.copy2(ROOT / "LICENSE-APACHE", out_dir / "LICENSE-APACHE")

    pkg_json = {
        "name": args.name,
        "version": version,
        "description": description,
        "license": "MIT OR Apache-2.0",
        "repository": {
            "type": "git",
            "url": f"git+{repository}.git",
            "directory": "crates/charta-wasm",
        },
        "homepage": homepage,
        "bugs": {"url": f"{repository}/issues"},
        "keywords": [
            "pdf",
            "html-to-pdf",
            "css-paged-media",
            "pdf-ua",
            "wasm",
            "webassembly",
            "rust",
            "cloudflare-workers",
        ],
        "sideEffects": ["./bundler/charta_wasm.js"],
        "main": "./nodejs/charta_wasm.js",
        "module": "./bundler/charta_wasm.js",
        "types": "./web/charta_wasm.d.ts",
        "exports": {
            ".": {
                "types": "./web/charta_wasm.d.ts",
                "node": {
                    "require": "./nodejs/charta_wasm.js",
                    "default": "./nodejs/charta_wasm.js",
                },
                "browser": "./web/charta_wasm.js",
                "import": "./web/charta_wasm.js",
                "default": "./web/charta_wasm.js",
            },
            "./web": {
                "types": "./web/charta_wasm.d.ts",
                "default": "./web/charta_wasm.js",
            },
            "./bundler": {
                "types": "./bundler/charta_wasm.d.ts",
                "default": "./bundler/charta_wasm.js",
            },
            "./nodejs": {
                "types": "./nodejs/charta_wasm.d.ts",
                "default": "./nodejs/charta_wasm.js",
            },
            "./charta_wasm_bg.wasm": "./web/charta_wasm_bg.wasm",
        },
        "files": [
            "web/",
            "bundler/",
            "nodejs/",
            "README.md",
            "LICENSE-MIT",
            "LICENSE-APACHE",
        ],
    }

    (out_dir / "package.json").write_text(json.dumps(pkg_json, indent=2) + "\n", encoding="utf-8")
    print(f"Assembled unified npm package `{args.name}@{version}` at {out_dir}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
