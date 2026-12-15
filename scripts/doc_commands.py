#!/usr/bin/env python3
"""Run every `retina` command line in the README, the case studies and the examples, and check
that the lines the docs show after them appear in what they print (other output is allowed).

Each ```sh block is read line by line. A line that runs `retina` (optionally after
`mkdir -p DIR &&`) is executed with bash in a work directory that holds links to the footage.
Other lines (cargo install, ln -s, npx) are listed as skipped. When a ```text block follows a
```sh block, every line of it must appear in what that block's commands printed; `0x…` stands
for any hexadecimal address. For `jq` examples the whole output must match, line by line.

    python3 scripts/doc_commands.py --footage DIR \
        [--retina target/release/retina] [--work DIR] [--only TEXT] [--list]

Exit status: 0 when every command succeeds and every expected line is found, 1 otherwise.
"""

import argparse
import os
import re
import shutil
import sys
import tempfile
import time

import guard

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DOCS = ["README.md", "docs/CASE_STUDIES.md", "examples/README.md"]
RUNS = re.compile(r"^(mkdir -p \S+ && )?retina(\s|$)")


def blocks(path):
    """Yield (lang, lines, line_no) for each fenced block of a Markdown file."""
    lang, buf, start = None, [], 0
    with open(path, encoding="utf-8") as f:
        for no, line in enumerate(f, 1):
            line = line.rstrip("\n")
            if lang is None:
                m = re.match(r"^\s*```(\w*)\s*$", line)
                if m:
                    lang, buf, start = m.group(1) or "text", [], no
            elif re.match(r"^\s*```\s*$", line):
                yield lang, buf, start
                lang = None
            else:
                buf.append(line.strip())


def cases():
    """[(doc, line, [commands], [skipped], [expected lines])]."""
    out = []
    for doc in DOCS:
        path = os.path.join(ROOT, doc)
        if not os.path.exists(path):
            continue
        last = None
        for lang, lines, no in blocks(path):
            if lang in ("sh", "bash"):
                cmds = [l for l in lines if RUNS.match(l)]
                skipped = [l for l in lines if l and not l.startswith("#") and not RUNS.match(l)]
                last = [doc, no, cmds, skipped, []]
                out.append(last)
            elif lang == "text" and last is not None and not last[4]:
                last[4] = [l for l in lines if l]
                last = None
            else:
                last = None
    return out


def pattern(line):
    parts = [re.escape(p) for p in line.split("0x…")]
    return re.compile(r"0x[0-9a-f]+".join(parts))


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--footage", required=True, help="directory with the development clips (docs/FOOTAGE.md)")
    built = os.path.join(ROOT, "target/release/retina")
    ap.add_argument("--retina", default=built if os.path.exists(built) else shutil.which("retina"),
                    help="the binary to test (default: this checkout's target/release/retina, else retina on PATH)")
    ap.add_argument("--work", help="work directory (default: a new temporary directory)")
    ap.add_argument("--only", help="run only commands that contain this text")
    ap.add_argument("--list", action="store_true", help="list the commands and exit")
    a = ap.parse_args()

    found = cases()
    if a.list:
        for doc, no, cmds, skipped, expect in found:
            for c in cmds:
                print(f"{doc}:{no}: {c}")
            for c in skipped:
                print(f"{doc}:{no}: (skipped) {c}")
        return 0

    retina = os.path.abspath(a.retina)
    if not os.access(retina, os.X_OK):
        sys.exit(f"no retina binary at {retina}: build it or pass --retina")
    # Absolute: the commands run in the work directory, and the links are read from there.
    work = os.path.abspath(os.path.expanduser(a.work)) if a.work else tempfile.mkdtemp(prefix="retina-docs-")
    os.makedirs(work, exist_ok=True)
    bindir = os.path.join(work, ".bin")
    os.makedirs(bindir, exist_ok=True)
    link = os.path.join(bindir, "retina")
    if os.path.lexists(link):
        os.remove(link)
    os.symlink(retina, link)
    footage = os.path.abspath(os.path.expanduser(a.footage))
    if not os.path.isdir(footage):
        sys.exit(f"no footage directory at {footage}")
    clip = os.path.join(work, "try.mp4")
    source = os.path.join(ROOT, "docs", "assets", "try.mp4")
    if not os.path.lexists(clip):
        os.symlink(source, clip)
    elif not os.path.samefile(source, clip):
        sys.exit(f"{clip} is not the README clip; choose an empty work directory")
    for f in os.listdir(footage):
        dst = os.path.join(work, f)
        if not os.path.lexists(dst):
            os.symlink(os.path.join(footage, f), dst)
    env = dict(os.environ, PATH=bindir + os.pathsep + os.environ["PATH"])

    failed = ran = 0
    for doc, no, cmds, skipped, expect in found:
        if a.only:
            cmds = [c for c in cmds if a.only in c]
            if not cmds:
                continue
        printed = ""
        for c in cmds:
            t = time.time()
            p = guard.run(["bash", "-c", c], cwd=work, env=env)  # under its memory and time limits
            p.stdout, p.stderr = p.stdout.decode(errors="replace"), p.stderr.decode(errors="replace")
            if p.limit:
                p.stderr += f"\nstopped at {p.limit}"
            ran += 1
            printed += p.stdout + p.stderr
            ok = p.returncode == 0 and not p.limit
            failed += not ok
            print(f"{'ok  ' if ok else 'FAIL'} {time.time() - t:6.2f} s  {doc}:{no}  {c[:110]}")
            if not ok:
                print("     " + "\n     ".join((p.stderr or p.stdout).strip().splitlines()[-5:]))
        if expect and not a.only and any("jq " in cmd for cmd in cmds):
            if [line.strip() for line in printed.splitlines()] != expect:
                print(f"FAIL unexpected JSON output ({doc}:{no}): {printed}")
                failed += 1
            continue
        for line in expect if not a.only else []:
            if not pattern(line).search(printed):
                failed += 1
                print(f"FAIL expected output not printed ({doc}:{no}): {line}")
        for c in skipped:
            print(f"skip           {doc}:{no}  {c[:110]}")
    print(f"{ran} commands, {failed} failures; outputs in {work}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
