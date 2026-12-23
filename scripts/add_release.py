#!/usr/bin/env python3
"""Put the version of a build into its metainfo file, where Flatpak and GNOME Software read it.

Usage: python3 add_release.py METAINFO VERSION TIMESTAMP

Leaves the file as it is if it describes that version already.
"""
import re
import sys


def with_release(text, version, timestamp):
    if f'<release version="{version}"' in text:
        return text
    kind = "development" if version.endswith("-dev") else "stable"
    line = f'    <release version="{version}" type="{kind}" timestamp="{int(timestamp)}"/>'
    text, found = re.subn(r"^  <releases>$", lambda tag: f"{tag.group()}\n{line}", text, flags=re.MULTILINE)
    if found != 1:
        sys.exit("the metainfo has no single line with <releases>")
    return text


if __name__ == "__main__":
    path, version, timestamp = sys.argv[1:]
    with open(path, encoding="utf-8") as file:
        text = file.read()
    with open(path, "w", encoding="utf-8") as file:
        file.write(with_release(text, version, timestamp))
