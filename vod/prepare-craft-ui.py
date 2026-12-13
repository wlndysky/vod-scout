#!/usr/bin/env python3
"""Prepare the pinned Craft UI patches and recognition runtime for Cargo."""

import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import tomllib
from urllib.request import urlopen

ROOT = Path(__file__).resolve().parent.parent
FILMCRAFT = ROOT / "native" / "filmcraft"
DEST = ROOT / "vod" / ".build" / "craft-ui"
RUNTIME_DEST = DEST.parent / "runtime"
RUNTIME_PIN = ROOT / "vod" / "runtime-pin.toml"
PATCHES = tuple(ROOT / "vod" / name for name in ("craft-ui-command-labels.patch", "craft-ui-dialog-title.patch", "craft-ui-text-field-resting.patch"))
CRATES = {
    "crates/ui-contract": ("Cargo.toml", "build.rs", "fonts", "icons", "src"),
    "crates/ui-panels": ("Cargo.toml", "src"),
    "crates/ui-widgets": ("Cargo.toml", "src"),
}


def git(*args, cwd=None, **options):
    return subprocess.run(["git", *args], cwd=cwd, check=True, **options)


def inherited_manifest(source, url, revision):
    upstream = tomllib.loads((source / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]
    contract = source / "crates/ui-contract/Cargo.toml"
    text = contract.read_text(encoding="utf-8").replace('path = "../font-catalog"', f'git = "{url}", rev = "{revision}"')
    contract.write_text(text, encoding="utf-8", newline="\n")
    lines = ['[workspace]', f'members = {json.dumps(list(CRATES))}', 'resolver = "3"', '', '[workspace.package]']
    for key, value in upstream["package"].items():
        if isinstance(value, str):
            lines.append(f"{key} = {json.dumps(value)}")
    lines += ['', '[workspace.dependencies]']
    names = set()
    for path in CRATES:
        crate = tomllib.loads((source / path / "Cargo.toml").read_text(encoding="utf-8"))
        for table in (crate, *crate.get("target", {}).values()):
            for section in ("dependencies", "build-dependencies", "dev-dependencies"):
                names.update(name for name, spec in table.get(section, {}).items() if isinstance(spec, dict) and spec.get("workspace"))
    for name in sorted(names):
        definition = upstream["dependencies"][name]
        if isinstance(definition, str):
            value = json.dumps(definition)
        else:
            definition = definition.copy()
            if definition.pop("path", None) is not None:
                definition.update(git=url, rev=revision)
            value = "{ " + ", ".join(f"{key} = {json.dumps(item)}" for key, item in definition.items()) + " }"
        lines.append(f"{name} = {value}")
    lines += ['', '[workspace.lints.rust]', 'unsafe_code = "forbid"', '']
    (source / "Cargo.toml").write_text("\n".join(lines), encoding="utf-8", newline="\n")


def runtime_matches(path, pin):
    if not path.is_file() or path.stat().st_size != pin["size"]:
        return False
    with path.open("rb") as archive:
        return hashlib.file_digest(archive, "sha256").hexdigest() == pin["sha256"]


def prepare_runtime(source):
    pin = tomllib.loads(RUNTIME_PIN.read_text(encoding="utf-8"))
    release = f'https://github.com/NVIDIA/NeMo-Speech.cpp/releases/tag/v{pin["version"]}'
    asset = f'{release.replace("/tag/", "/download/")}/{pin["package"]}.zip'
    RUNTIME_DEST.mkdir(parents=True, exist_ok=True)
    destination = RUNTIME_DEST / "nemo-speech.zip"
    if source is not None or not runtime_matches(destination, pin):
        with tempfile.TemporaryDirectory(dir=RUNTIME_DEST) as tmp:
            staged = Path(tmp) / destination.name
            if source is not None:
                shutil.copyfile(source, staged)
            else:
                with urlopen(asset, timeout=60) as response, staged.open("wb") as archive:
                    shutil.copyfileobj(response, archive)
            if not runtime_matches(staged, pin):
                raise SystemExit(f'Runtime archive must match the pinned size and SHA-256: {source or asset}')
            staged.replace(destination)
    constants = {
        "VERSION": pin["version"], "REVISION": pin["revision"], "RELEASE": release,
        "PACKAGE": pin["package"], "PACKAGE_HASH": pin["sha256"],
    }
    rust = "".join(f"const {key}: &str = {json.dumps(value)};\n" for key, value in constants.items())
    rust += f'const PACKAGE_BYTES: u64 = {pin["size"]};\n'
    target = RUNTIME_DEST / "pin.rs"
    if not target.is_file() or target.read_text(encoding="utf-8") != rust:
        target.write_text(rust, encoding="utf-8", newline="\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checkout", type=Path, nargs="?", help="Git repository already containing the pinned Craft commit")
    parser.add_argument("--runtime-archive", type=Path, help="Use a local copy of the exact NVIDIA ZIP instead of downloading it")
    args = parser.parse_args()
    prepare_runtime(args.runtime_archive)
    craft = tomllib.loads((FILMCRAFT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["dependencies"]["craft"]
    url, revision = craft["git"], craft["rev"]
    fingerprint = hashlib.sha256(revision.encode())
    for path in (*PATCHES, Path(__file__)):
        fingerprint.update(path.read_bytes())
    stamp = fingerprint.hexdigest()
    stamp_path = DEST / ".vod-patch"
    if stamp_path.is_file() and stamp_path.read_text(encoding="utf-8") == stamp:
        return

    DEST.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=DEST.parent) as tmp:
        scratch = Path(tmp)
        checkout = args.checkout
        if checkout is None:
            checkout = scratch / "upstream.git"
            git("init", "--quiet", "--bare", checkout)
            git("fetch", "--quiet", "--depth=1", url, revision, cwd=checkout)
        tree = scratch / "tree"
        tree.mkdir()
        paths = ("Cargo.toml", *(f"{crate}/{part}" for crate, parts in CRATES.items() for part in parts))
        # Git archive follows checkout line-ending settings, including in a bare repository.
        archive = git('-c', 'core.autocrlf=false', '-c', 'core.eol=lf', 'archive', revision, *paths, cwd=checkout, stdout=subprocess.PIPE).stdout
        with tarfile.open(fileobj=io.BytesIO(archive)) as tar:
            tar.extractall(tree, filter="data")
        env = dict(os.environ, GIT_CEILING_DIRECTORIES=str(scratch))
        git("-c", "core.autocrlf=false", "apply", "--whitespace=error", *PATCHES, cwd=tree, env=env)
        inherited_manifest(tree, url, revision)
        (tree / stamp_path.name).write_text(stamp, encoding="utf-8")
        if DEST.exists():
            shutil.rmtree(DEST)
        tree.replace(DEST)


if __name__ == "__main__":
    main()
