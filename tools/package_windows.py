#!/usr/bin/env python3
"""Pack the Windows build into one zip that runs without installing.

Usage (after `cargo build --release -p sonolux -p sonolux-gui` on Windows):

    python tools/package_windows.py [--bin-dir target/release] [--out target/windows]

Writes OUT/Sonolux-VERSION-windows-x64.zip and prints its path. Everything in
it sits in one folder: the two programs, the gallery pictures, a short
READ ME and the licences that must travel with the programs.
"""

import argparse
import re
import shutil
import subprocess
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TARGET = "x86_64-pc-windows-msvc"


def version():
    text = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    return re.search(r'^version = "([^"]+)"', text, re.M).group(1)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--bin-dir", type=Path, default=ROOT / "target/release")
    parser.add_argument("--out", type=Path, default=ROOT / "target/windows")
    args = parser.parse_args()

    name = f"Sonolux-{version()}-windows-x64"
    folder = args.out / name
    shutil.rmtree(folder, ignore_errors=True)
    folder.mkdir(parents=True)
    for program in ("sonolux.exe", "sonolux-gui.exe"):
        shutil.copy2(args.bin_dir / program, folder / program)
    shutil.copytree(ROOT / "data/thumbnails", folder / "thumbnails")
    # Notepad has understood plain line feeds since 2018, older tools do not.
    for source, target in (("data/windows/README.txt", "README.txt"), ("LICENSE", "LICENSE.txt"),
                           ("THIRD_PARTY.md", "THIRD_PARTY.txt")):
        text = (ROOT / source).read_text(encoding="utf-8")
        (folder / target).write_text(text, encoding="utf-8", newline="\r\n")
    with open(folder / "THIRD_PARTY_LICENSES.txt", "wb") as notices:
        subprocess.run([sys.executable, ROOT / "tools/third_party_licenses.py", TARGET],
                       stdout=notices, check=True)

    archive = args.out / f"{name}.zip"
    with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        for f in sorted(folder.rglob("*")):
            if f.is_file():
                z.write(f, Path(name) / f.relative_to(folder))
    print(archive)
    return 0


if __name__ == "__main__":
    sys.exit(main())
