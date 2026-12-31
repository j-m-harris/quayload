#!/usr/bin/env python3
"""Writes the licences of every Rust package and bundled library in a build.

licences.py [--platform <target>] <output file> [bundled library ...]

The platform is 64-bit x86 Linux if none is given.
"""

import json
import re
import shutil
import subprocess
import sys
from pathlib import Path

NAMES = re.compile(r"^(licen[cs]e|copying|notice|unlicense|copyright)", re.I)
MIT = """Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated
documentation files (the "Software"), to deal in the Software without restriction, including without limitation the
rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit
persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the
Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE
WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR
COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR
OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
"""


def packages(platform):
    command = ["cargo", "metadata", "--locked", "--format-version", "1"]
    command += ["--filter-platform", platform]
    data = json.loads(subprocess.run(command, check=True, capture_output=True).stdout)
    used = {node["id"] for node in data["resolve"]["nodes"]}
    found = [p for p in data["packages"] if p["id"] in used and p["source"]]
    return sorted(found, key=lambda p: (p["name"], p["version"]))


def library(path):
    """The Debian package that a library came from, and its copyright file."""
    if not shutil.which("dpkg"):
        return Path(path).name, None
    for name in (path, str(Path(path).resolve())):
        for candidate in (name, name.removeprefix("/usr")):
            owner = subprocess.run(["dpkg", "-S", candidate], capture_output=True, text=True).stdout
            if owner:
                package = owner.split(":")[0]
                return package, Path(f"/usr/share/doc/{package}/copyright").read_text()
    sys.exit(f"No package owns {path}")


def main(output, *libraries, platform="x86_64-unknown-linux-gnu"):
    texts, summary, apache = {}, [], None
    for package in packages(platform):
        name = f"{package['name']} {package['version']}"
        licence = package["license"] or sys.exit(f"{name} declares no licence")
        summary.append(f"{name}: {licence}. {package['repository'] or ''}".rstrip())
        folder = Path(package["manifest_path"]).parent
        files = sorted(f for f in folder.iterdir() if f.is_file() and NAMES.match(f.name))
        for file in files:
            text = file.read_text(encoding="utf-8", errors="replace").strip()
            texts.setdefault(text, []).append(name)
            if text.startswith("Apache License") and "END OF TERMS" in text:
                apache = text
        if not files:
            authors = ", ".join(re.sub(r"\s*<.*?>", "", a) for a in package["authors"]) or f"the {name} authors"
            missing = f"Copyright {authors}\n\n{MIT}" if "MIT" in licence else None
            if missing is None and "Apache-2.0" in licence:
                missing = "Licensed under the Apache License, Version 2.0, included in this file."
            texts.setdefault(missing or sys.exit(f"{name} has no licence text"), []).append(name)
    if apache is None:
        sys.exit("The Apache License text wasn't found")
    for path in libraries:
        name, text = library(path)
        summary.append(f"{name}: bundled library")
        if text:
            texts.setdefault(text.strip(), []).append(name)
        else:
            print(f"No licence text for {name}. Don't distribute this build.", file=sys.stderr)
    line = "\n\n" + "=" * 100 + "\n\n"
    parts = ["QuayLoad includes the software below.\n\n" + "\n".join(summary)]
    parts += [", ".join(dict.fromkeys(names)) + "\n\n" + text for text, names in texts.items()]
    Path(output).write_text(line.join(parts) + "\n", encoding="utf-8")


arguments = sys.argv[1:]
if arguments[0] == "--platform":
    main(*arguments[2:], platform=arguments[1])
else:
    main(*arguments)
