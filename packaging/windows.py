#!/usr/bin/env python3
"""The parts of windows.sh that Git Bash has no tools for.

windows.py check <program> <folder> ...    fails if the program names any of the folders, or needs an unusual library
windows.py pack <folder> <zip file>        packs the folder, with the folder itself at the top
"""

import re
import sys
import zipfile
from pathlib import Path

# Installed with the Visual C++ runtime, not with Windows.
EXTRA_LIBRARIES = re.compile(rb"(?:vcruntime|msvcp|concrt)\d+\w*\.dll", re.I)


def check(program, *folders):
    data = Path(program).read_bytes()
    lower = data.lower()
    for folder in folders:
        for spelling in {folder, folder.replace("\\", "/"), folder.replace("\\", "\\\\")}:
            for encoding in ("utf-8", "utf-16-le"):
                if spelling.lower().encode(encoding) in lower:
                    sys.exit(f"The build contains paths from {folder}")
    if found := EXTRA_LIBRARIES.search(data):
        sys.exit(f"The build needs {found.group().decode()}, which Windows doesn't include")


def pack(folder, output):
    folder = Path(folder)
    with zipfile.ZipFile(output, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as packed:
        for file in sorted(folder.iterdir()):
            packed.write(file, f"{folder.name}/{file.name}")


{"check": check, "pack": pack}[sys.argv[1]](*sys.argv[2:])
