#!/usr/bin/env python3
"""The notes of a GitHub release page from docs/RELEASE-<version>.md: relative links, which work
in the repository, become links to the files of the tag (a release page has no directory to be
relative to). Fails when a link points to a file that does not exist.

    python3 scripts/release_notes.py docs/RELEASE-0.8.0.md v0.8.0 > notes.md
"""
import os
import re
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
REPO = "https://github.com/ohernandezdev/retina"
LINK = re.compile(r"(\]\()([^)\s]+)(\))")


def absolute(text, doc, tag, missing):
    """`text` of the Markdown file `doc` (a path from the repository root) with absolute links."""
    def link(m):
        url = m.group(2)
        if re.match(r"[a-z][a-z0-9+.-]*:", url) or url.startswith("#"):
            return m.group(0)
        path, _, anchor = url.partition("#")
        path = os.path.normpath(os.path.join(os.path.dirname(doc), path)).replace(os.sep, "/")
        if path.startswith("../") or not os.path.exists(os.path.join(ROOT, path)):
            missing.append(url)
        return f"{m.group(1)}{REPO}/blob/{tag}/{path}{'#' + anchor if anchor else ''}{m.group(3)}"
    return LINK.sub(link, text)


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    doc, tag = os.path.relpath(os.path.abspath(sys.argv[1]), ROOT), sys.argv[2]
    missing = []
    with open(os.path.join(ROOT, doc), encoding="utf-8") as f:
        out = absolute(f.read(), doc, tag, missing)
    if missing:
        sys.exit(f"{doc}: links to files that do not exist: {', '.join(missing)}")
    sys.stdout.write(out)


if __name__ == "__main__":
    main()
