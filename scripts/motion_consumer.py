#!/usr/bin/env python3
"""A small consumer of Retina Motion (RM-06) that uses only the documented command line and JSON.

It ingests saved sessions, retrieves evidence and verifies a correction. It reads no index, no
label, no source file of Retina and imports nothing but the standard library.

    python3 scripts/motion_consumer.py --retina BIN review SESSION --out DIR
    python3 scripts/motion_consumer.py --retina BIN verify BEFORE AFTER --out DIR
    python3 scripts/motion_consumer.py --retina BIN demo --work DIR

Exit status of `review`: 0 reviewed. Of `verify`: 0 the correction is verified (every defect that
was there is fixed, or both recordings are clean, and nothing is unresolved or warned about), 20 a
regression was found, 21 certainty is withheld (a warning, insufficient evidence, incomparable
recordings, a defect that persists, a fix beside a remaining defect), 1 an operational error,
2 bad arguments. A contract it does not know is refused (22).
"""
import argparse
import json
import os
import struct
import subprocess
import sys

SUPPORTED = 1  # the contract version this consumer was written against
PNG = b"\x89PNG\r\n\x1a\n"


class Refused(Exception):
    pass


def run(retina, args, timeout=600):
    """Runs `retina motion ...` and returns (exit status, parsed JSON). Errors are never swallowed."""
    p = subprocess.run([retina, "motion"] + args + ["--json"], capture_output=True, text=True, timeout=timeout)
    try:
        doc = json.loads(p.stdout)
    except ValueError:
        raise RuntimeError("no JSON on stdout (exit %d): %s" % (p.returncode, p.stderr.strip()[:300]))
    return p.returncode, doc


def check_schema(doc, name):
    """Refuses another major version of a schema; unknown fields are ignored by never being read."""
    schema = doc.get("schema", "")
    base, _, ver = schema.partition("/")
    if base != name or not ver.isdigit():
        raise Refused("expected schema %s/N, got %r" % (name, schema))
    if int(ver) != SUPPORTED:
        raise Refused("schema %s is version %s; this consumer reads version %d" % (name, ver, SUPPORTED))


def contract(retina):
    code, c = run(retina, ["contract"])
    if code != 0:
        raise RuntimeError("motion contract exited %d" % code)
    check_schema(c, "retina-motion-contract")
    if c["contract"]["version"] != SUPPORTED:
        raise Refused("contract version %s" % c["contract"]["version"])
    return c


def png_size(path):
    with open(path, "rb") as f:
        head = f.read(24)
    if head[:8] != PNG or head[12:16] != b"IHDR":
        raise RuntimeError("%s is not a PNG" % path)
    return struct.unpack(">II", head[16:24])


def retrieve(strip, root):
    """Opens every image of a frame strip: it exists, is a PNG of the reported size, in display order."""
    got, last = [], -1
    for im in strip.get("images", []):
        path = os.path.join(root, im["file"])
        w, h = png_size(path)
        if [w, h] != im["size"] or os.path.getsize(path) != im["bytes"]:
            raise RuntimeError("%s does not match its report" % im["file"])
        if im["pos"] < last:
            raise RuntimeError("images are not in display order at %s" % im["file"])
        last = im["pos"]
        got.append({"file": im["file"], "pos": im["pos"], "pts_s": im["pts_s"], "size": [w, h], "bytes": im["bytes"]})
    return got


def cmd_review(a):
    contract(a.retina)
    code, r = run(a.retina, ["review", a.session, "--out", a.out])
    if code != 0:
        raise RuntimeError("motion review exited %d: %s" % (code, r.get("error", "")))
    check_schema(r, "retina-motion-review")
    out = []
    for f in r["findings"]:
        out.append({
            "id": f["id"], "severity": f["severity"], "class": f["class"], "object": f["object"], "animation": f["animation"],
            "frames": f["interval"]["frames"], "confidence": f["confidence"]["level"], "observed": f["observed"],
            "images": retrieve(f["evidence"], a.out) if f["evidence"].get("status") == "written" else [],
            "planned_frames": [p["pos"] for p in f["evidence"].get("planned_frames", [])],
        })
    cov = r["coverage"]
    summary = {"findings": out, "coverage": {"catalog": cov["catalog"], "declared": cov["declared"], "seen": cov["seen"], "never_triggered": cov["never_triggered"]},
               "missing_capabilities": [m["capability"] for m in r.get("missing_capabilities", [])]}
    print(json.dumps(summary, indent=2))
    return 0


def cmd_verify(a):
    contract(a.retina)
    code, r = run(a.retina, ["compare", a.before, a.after] + (["--out", a.out] if a.out else []))
    if code in (1, 2, 3):
        raise RuntimeError("motion compare exited %d: %s" % (code, r.get("error", "")))
    check_schema(r, "retina-motion-compare")
    # The exit status and the report say the same thing; a mismatch is a bug, not a verdict.
    if code != r["exit_status"]:
        raise RuntimeError("exit status %d but the report says %d" % (code, r["exit_status"]))
    items = [(p["unit"], i) for p in r["pairs"] for i in p["items"]]
    verdict = {
        "outcome": r["outcome"], "exit_status": code,
        "differences": [d["field"] for d in r["differences"] if d["effect"] == "blocks_comparison"],
        "items": [{"unit": u, "class": i["class"], "region": i["region"], "outcome": i["outcome"], "reasons": [x["code"] for x in i["reasons"]]} for u, i in items],
        "unmatched": [{"unit": p["unit"], "outcome": p["outcome"], "reasons": [x["code"] for x in p["reasons"]]} for p in r["pairs"] if p["outcome"] in ("incomparable", "insufficient_evidence") and not p["items"]],
    }
    if a.out:
        verdict["evidence"] = {}
        for u, i in items:
            ev = i.get("evidence") or {}
            for side in ("before", "after"):
                if ev.get(side, {}).get("status") == "written":
                    verdict["evidence"].setdefault("%s %s" % (u, i["id"]), {})[side] = retrieve(ev[side], a.out)
    withheld = withheld_reasons(r, items)
    verdict["withheld"] = withheld
    status = 20 if r["outcome"] == "regression" else (21 if withheld else 0)
    verdict["verified"] = status == 0
    print(json.dumps(verdict, indent=2))
    return status


def withheld_reasons(r, items):
    """Why a correction cannot be called verified. Empty only for a genuine fix (every item fixed, at
    least one) or a clean unchanged pair (no defect on either side), with nothing unresolved."""
    why = []
    for w in r.get("warnings", []):
        if w.get("effect") != "none":  # an unknown effect is read as the cautious one
            why.append("warning:%s" % w.get("code"))
    for p in r["pairs"]:
        if p["outcome"] not in ("fixed", "unchanged", "new_regression"):
            # insufficient_evidence, incomparable, and any value this consumer does not know (read as the cautious one)
            why.append("%s:%s" % (p["outcome"], p["unit"]))
    for u, i in items:
        if i["outcome"] == "unchanged":
            why.append("defect_persists:%s %s" % (u, i["id"]))
        elif i["outcome"] != "fixed" and i["outcome"] != "new_regression":
            why.append("unresolved:%s %s" % (u, i["id"]))
    if r["outcome"] == "fixed" and not any(i["outcome"] == "fixed" for _, i in items):
        why.append("no_fixed_item")
    if r["outcome"] not in ("fixed", "unchanged", "regression"):
        why.append("outcome:%s" % r["outcome"])
    return why


def demo(a):
    """Generates the synthetic set and verifies a correction, a clean pair, a regression, a negative control and two pairs whose defect stays."""
    gen = os.path.join(a.work, "rm06")
    p = subprocess.run([a.retina, "gen", "--scenario", "motion-rm06", "--seed", "1", "--out", gen], capture_output=True, text=True)
    if p.returncode != 0:
        raise RuntimeError("gen failed: " + p.stderr.strip()[:300])
    rec = lambda n: os.path.join(gen, "recordings", n)
    rows = []
    # (what it shows, before, after, the status the consumer must reach)
    for what, b, af, want in [
        ("correction", "r03", "r01", 0),
        ("clean unchanged", "r01", "r02", 0),
        ("regression", "r01", "r03", 20),
        ("negative control (capture gap)", "r03", "r06", 21),
        ("defect persists", "r03", "r04", 21),
        ("fix beside a remaining defect", "r18", "r11", 21),
    ]:
        ns = argparse.Namespace(retina=a.retina, before=rec(b), after=rec(af), out=os.path.join(a.work, "verify-%s-%s" % (b, af)))
        got = cmd_verify(ns)
        rows.append((what, b, af, got, want))
    ns = argparse.Namespace(retina=a.retina, session=rec("r03"), out=os.path.join(a.work, "review-r03"))
    cmd_review(ns)
    bad = [r for r in rows if r[3] != r[4]]
    print("\n%-34s %-4s %-4s %-6s %s" % ("case", "from", "to", "status", "expected"))
    for r in rows:
        print("%-34s %-4s %-4s %-6d %d %s" % (r[0], r[1], r[2], r[3], r[4], "" if r[3] == r[4] else "MISMATCH"))
    return 1 if bad else 0


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--retina", required=True, help="the retina binary")
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("review")
    r.add_argument("session")
    r.add_argument("--out", required=True)
    v = sub.add_parser("verify")
    v.add_argument("before")
    v.add_argument("after")
    v.add_argument("--out")
    d = sub.add_parser("demo")
    d.add_argument("--work", required=True)
    a = ap.parse_args()
    try:
        return {"review": cmd_review, "verify": cmd_verify, "demo": demo}[a.cmd](a)
    except Refused as e:
        print("refused: %s" % e, file=sys.stderr)
        return 22
    except (RuntimeError, OSError, subprocess.TimeoutExpired) as e:
        print("error: %s" % e, file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
