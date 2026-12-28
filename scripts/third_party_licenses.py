#!/usr/bin/env python3
"""Writes the licenses of the libraries that are part of the program into one text file:
  scripts/third_party_licenses.py <target, such as x86_64-unknown-linux-gnu> <file>
Run by the build of the Flatpak. It needs the sources of the crates and no network. It fails if the license of a library has no text."""

import json
import os
import re
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

HERE = Path(__file__).resolve().parent.parent
# The texts for crates that name a license but leave its text out.
STANDARD = {file.stem: file for file in (HERE / "packaging/licenses").glob("*.txt")}
NAME = re.compile(r"(licen[sc]es?|copying|notice|unlicense|copyright|ofl)([-_.].*)?", re.IGNORECASE)
LINE = "=" * 100


def linked(metadata):
    """The packages that end up in the program: neither tools of the build nor of the tests."""
    packages = {package["id"]: package for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    waiting = [id for id, package in packages.items() if package["name"] == "rumble"]
    found = set(waiting)
    while waiting:
        for dep in nodes[waiting.pop()]["deps"]:
            if dep["pkg"] not in found and any(kind["kind"] is None for kind in dep["dep_kinds"]):
                found.add(dep["pkg"])
                waiting.append(dep["pkg"])
    libraries = [packages[id] for id in found if packages[id]["source"]]
    return sorted(libraries, key=lambda package: (package["name"], package["version"]))


def is_license(path):
    return NAME.fullmatch(path.name) or NAME.fullmatch(path.parent.name)


def license_files(package):
    """In the folder of the crate, also of a C library inside it. The crates of a repository can share the files of its top folder."""
    folder = Path(package["manifest_path"]).parent
    files = [Path(top) / name for top, _, names in os.walk(folder) for name in names]
    files = [file for file in files if is_license(file) and file.suffix not in (".rs", ".py", ".go", ".h", ".c")]
    if not files and package["source"].startswith("git+"):
        repository = re.search(r"/([^/?#]+?)(\.git)?[?#]", package["source"]).group(1)
        tops = [*Path("flatpak-cargo/git").glob(f"{repository}-*"), *folder.parents[:2]]
        files = [file for top in tops for file in top.iterdir() if file.is_file() and NAME.fullmatch(file.name)]
    return sorted(files)


def main(target, out):
    command = ["cargo", "metadata", "--offline", "--locked", "--format-version", "1", "--filter-platform", target]
    libraries = linked(json.loads(subprocess.check_output(command, cwd=HERE)))
    users = defaultdict(list)  # license text -> the libraries it came with
    standard, missing = defaultdict(list), []
    for package in libraries:
        name = f"{package['name']} {package['version']}"
        texts = {file.read_text(encoding="utf-8", errors="replace").strip() for file in license_files(package)} - {""}
        for text in texts:
            users[text].append(name)
        if not texts:
            known = [id for id in re.findall(r"[\w.-]+", package["license"] or "") if id in STANDARD]
            if known:
                authors = ", ".join(re.sub(r" *<[^>]*>", "", author) for author in package["authors"])
                standard[known[0]].append(f"{name}, by {authors or 'its contributors'}")
            else:
                missing.append(f"{name}: {package['license']}")
    if missing:
        sys.exit("No license text for:\n  " + "\n  ".join(missing))
    standard["MIT"].append("The Rust standard library, by The Rust Project contributors")
    standard["Apache-2.0"].append("The sound profiles of positional audio, changed from the SADIE II database, Copyright 2018, University of York")

    lines = ["Rumble contains the libraries below. The source of each is at the address beside it.", ""]
    for package in libraries:
        address = f"https://crates.io/crates/{package['name']}/{package['version']}"
        if package["source"].startswith("git+"):
            address = package["source"].removeprefix("git+").split("?")[0] + " at " + package["source"].split("#")[-1]
        lines.append(f"{package['name']} {package['version']} ({package['license']}): {address}")
    for id, names in sorted(standard.items()):
        lines += ["", LINE, *names, LINE, "", STANDARD[id].read_text(encoding="utf-8").strip()]
    for text, names in sorted(users.items(), key=lambda entry: entry[1]):
        lines += ["", LINE, ", ".join(names), LINE, "", text]
    Path(out).write_text("\n".join(lines) + "\n", encoding="utf-8")
    print(f"{len(libraries)} libraries, {len(users) + len(standard)} license texts")


if __name__ == "__main__":
    main(*sys.argv[1:])
