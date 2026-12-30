"""Prints what CHANGELOG.md says of a version, for the page of its release on GitHub.

usage: python3 .github/release-notes.py 0.3.0

A line break inside a paragraph shows on that page, unlike on the page of a file, and a link to a file
of the repository leads nowhere from there. So paragraphs are joined, and such links name the tag."""

import pathlib
import re
import sys

version = sys.argv[1]
changes = (pathlib.Path(__file__).parent.parent / "CHANGELOG.md").read_text(encoding="utf-8")
section = re.search(rf"^## {re.escape(version)}\n(.*?)(?=^## |\Z)", changes, re.M | re.S)
if section is None:
    sys.exit(f"CHANGELOG.md has no section {version}")

lines = []
for line in section[1].strip().splitlines():
    # What begins a block of its own: a heading, an item of a list, a row of a table.
    begins = re.match(r"\s*(#|- |\||```)", line) or not line.strip()
    if lines and lines[-1].strip() and not begins and not re.match(r"\s*(#|\||```)", lines[-1]):
        lines[-1] += " " + line.strip()
    else:
        lines.append(line)

files = f"https://github.com/biggo-analytics/biggo/blob/v{version}/"
print(re.sub(r"\]\((?!https?:|#)", f"]({files}", "\n".join(lines)))
