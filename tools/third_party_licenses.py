#!/usr/bin/env python3
"""Write the licence notices that must accompany Sonolux binaries.

The release binaries statically link a few hundred Rust crates. Their MIT,
BSD, ISC, Zlib, ... licences require the copyright notice and licence text
to ship with binary copies. This script collects, for every crate linked
into `sonolux` and `sonolux-gui` (normal dependencies only: build
scripts and proc-macros do not end up in the binaries), the licence files
the crate itself ships (LICENSE*, COPYING*, NOTICE*, ...), plus the bundled
fonts, and writes one plain-text file.

Usage (from anywhere in the repository; needs `cargo` and the crates in
Cargo's local registry, i.e. after a build):

    python3 tools/third_party_licenses.py > THIRD_PARTY_LICENSES.txt

An argument names another target than Linux: `x86_64-pc-windows-msvc`.
`tools/install.sh` runs it and installs the result next to THIRD_PARTY.md.
Crates that ship no licence file are listed with their SPDX expression,
authors and repository so their notices can be found.
"""

import json
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BINARIES = ("sonolux", "sonolux-gui")
LINUX = "x86_64-unknown-linux-gnu"
LICENCE_PREFIXES = ("license", "licence", "copying", "notice", "unlicense", "copyright", "authors")
# Files of crates that embed assets with their own licences.
EXTRA_FILES = {
    "epaint_default_fonts": ["fonts/OFL.txt", "fonts/UFL.txt", "fonts/Hack-Regular.txt",
                             "fonts/emoji-icon-font-mit-license.txt"],
}
OWN_ASSETS = [
    ("Inter font (on-screen display)", "crates/sonolux-render/assets/fonts/LICENSE-Inter.txt"),
    ("Manrope font (control panel)", "crates/sonolux-gui/assets/fonts/OFL.txt"),
]


def metadata(target):
    out = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target],
        cwd=ROOT, check=True, capture_output=True, encoding="utf-8",
    ).stdout
    return json.loads(out)


def linked_packages(meta):
    """Packages reachable from the binaries through normal dependency edges."""
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    packages = {p["id"]: p for p in meta["packages"]}
    roots = [p["id"] for p in meta["packages"] if p["name"] in BINARIES and p["source"] is None]
    seen, stack = set(), list(roots)
    while stack:
        pid = stack.pop()
        if pid in seen:
            continue
        seen.add(pid)
        for dep in nodes[pid]["deps"]:
            if any(k["kind"] is None for k in dep["dep_kinds"]):
                stack.append(dep["pkg"])
    return sorted((packages[i] for i in seen if packages[i]["source"] is not None),
                  key=lambda p: (p["name"], p["version"]))


def licence_files(pkg):
    crate_dir = Path(pkg["manifest_path"]).parent
    files = []
    for entry in sorted(crate_dir.iterdir()):
        if entry.is_file() and entry.name.lower().startswith(LICENCE_PREFIXES):
            files.append(entry)
    if pkg.get("license_file"):
        f = crate_dir / pkg["license_file"]
        if f.is_file() and f not in files:
            files.append(f)
    for rel in EXTRA_FILES.get(pkg["name"], []):
        f = crate_dir / rel
        if f.is_file():
            files.append(f)
    return files


def read(path):
    return path.read_text(encoding="utf-8", errors="replace").strip()


def main():
    pkgs = linked_packages(metadata(sys.argv[1] if len(sys.argv) > 1 else LINUX))
    out = sys.stdout
    out.reconfigure(encoding="utf-8")
    rule = "=" * 78
    out.write("Third-party licences for the Sonolux binaries (sonolux, sonolux-gui)\n")
    out.write(f"{rule}\n\nSonolux itself is MIT-licensed (see LICENSE). The binaries contain the\n"
              f"following third-party software ({len(pkgs)} Rust crates and bundled fonts).\n"
              "MPL-2.0 crates (symphonia, option-ext) are used unmodified; their source\n"
              "code is available from crates.io and the repositories listed below.\n\n")
    out.write("Summary\n-------\n")
    for p in pkgs:
        out.write(f"{p['name']} {p['version']}: {p.get('license') or 'see licence file'}\n")
    out.write("\n")
    for title, rel in OWN_ASSETS:
        out.write(f"{rule}\n{title}\n{rule}\n{read(ROOT / rel)}\n\n")
    # Identical licence texts (most MIT/Apache copies) are printed once.
    by_text = {}
    missing = []
    for p in pkgs:
        files = licence_files(p)
        if not files:
            missing.append(p)
            continue
        for f in files:
            by_text.setdefault(read(f), []).append(f"{p['name']} {p['version']} ({f.name})")
    for text, users in by_text.items():
        out.write(f"{rule}\nUsed by: {', '.join(users)}\n{rule}\n{text}\n\n")
    if missing:
        out.write(f"{rule}\nCrates that ship no licence file (licence, authors, source)\n{rule}\n")
        out.write("Their licences are the standard texts of the same name reproduced above\n"
                  "(MIT, Apache-2.0, MPL-2.0, CC0-1.0); copyright belongs to the authors listed.\n\n")
        for p in missing:
            authors = ", ".join(p.get("authors") or []) or "unknown"
            out.write(f"{p['name']} {p['version']}: {p.get('license')}; {authors}; "
                      f"{p.get('repository') or 'https://crates.io/crates/' + p['name']}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
