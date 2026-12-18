#!/usr/bin/env python3
"""Scores `retina motion compare` on the RM-06 synthetic set against its frozen labels and measures cost.

    python3 scripts/motion_rm06_eval.py --retina BIN --work NEWDIR [--json]

Generates the set (`retina gen --scenario motion-rm06 --seed 1`) into WORK/set, runs every pair
twice (the first run builds the two indexes, the second reuses them) and prints one row per pair:
overall outcome and exit status against the label, unit outcomes, false-fix / false-regression
count, wall seconds, CPU seconds and peak RSS of the retina process (not of its children).
The labels are read here, never by Retina. Run it under a memory cap.
Exit status: 0 every pair matches and there is no false claim, 1 otherwise, 2 bad arguments.
"""
import argparse
import json
import os
import subprocess
import sys
import time


def run(argv, timeout=600):
    t0 = time.monotonic()
    p = subprocess.Popen(argv, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    out, err = p.communicate(timeout=timeout)
    return p.returncode, out.decode("utf-8", "replace"), err.decode("utf-8", "replace"), time.monotonic() - t0


def children():
    import resource
    r = resource.getrusage(resource.RUSAGE_CHILDREN)
    return r.ru_utime + r.ru_stime, r.ru_maxrss / 1024.0


def drawn(root, name):
    """Engine frames of the jumps the generator drew into a recording (its own truth file)."""
    with open(os.path.join(root, "labels", name + ".json")) as f:
        return [int(j["engine_frame"]) for j in json.load(f)["jumps"]]


def score(label, code, doc, root, pair):
    """Overall, exit and units must match; every expected item must be reported once, with the same
    unit, region, class and outcome and frames within 2 of a drawn jump; an extra item may only claim
    nothing (unchanged or insufficient_evidence)."""
    exp = label["expected"]
    units = {p["unit"]: p["outcome"] for p in doc.get("pairs", [])}
    bad = [u["unit"] for u in exp["units"] if units.get(u["unit"]) != u["outcome"]]
    bad += ["unlisted:" + u for u in units if u not in {x["unit"] for x in exp["units"]}]
    jb, ja = drawn(root, pair["before"].split("/")[-1]), drawn(root, pair["after"].split("/")[-1])
    got = [(p["unit"], i) for p in doc.get("pairs", []) for i in p["items"]]
    used, missing = set(), []
    for want in exp.get("items", []):
        hit = None
        for k, (u, i) in enumerate(got):
            if k in used or u != want["unit"] or i["class"] != want["class"] or i["region"] != want["region"] or i["outcome"] != want["outcome"]:
                continue
            after_side = want["outcome"] == "new_regression" or i.get("before") is None
            f = (i.get("after") if after_side else i.get("before"))["frames"]
            if any(f[0] - 2 <= t < f[1] + 2 for t in (ja if after_side else jb)):
                hit = k
                break
        if hit is None:
            missing.append(want["unit"] + " " + want["outcome"])
        else:
            used.add(hit)
    extra_claims = [k for k, (u, i) in enumerate(got) if k not in used and i["outcome"] not in ("unchanged", "insufficient_evidence")]
    return {"overall": doc.get("outcome"), "exit": code, "units_ok": not bad, "bad_units": bad, "missing_items": missing,
            "false_claims": len(extra_claims),
            "ok": doc.get("outcome") == exp["overall"] and code == exp["exit"] and not bad and not missing and not extra_claims}


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--retina", required=True)
    ap.add_argument("--work", required=True, help="a new or empty directory")
    ap.add_argument("--json", action="store_true")
    a = ap.parse_args()
    if os.path.exists(a.work) and os.listdir(a.work):
        print("--work must be new or empty", file=sys.stderr)
        return 2
    root = os.path.join(a.work, "set")
    os.makedirs(a.work, exist_ok=True)
    code, _, err, _ = run([a.retina, "gen", "--scenario", "motion-rm06", "--seed", "1", "--out", root])
    if code != 0:
        print("gen failed: " + err[:300], file=sys.stderr)
        return 1
    rows = []
    for p in json.load(open(os.path.join(root, "pairs.json")))["pairs"]:
        label = json.load(open(os.path.join(root, "labels", p["pair"] + ".json")))
        argv = [a.retina, "motion", "compare", os.path.join(root, p["before"]), os.path.join(root, p["after"]), "--json"]
        row = {"pair": p["pair"], "name": label["name"]}
        for phase in ("cold", "warm"):
            c0, _ = children()
            code, out, err, wall = run(argv)
            c1, rss = children()
            try:
                doc = json.loads(out)
            except ValueError:
                row["error"] = "no JSON (exit %d): %s" % (code, err[:200])
                break
            row[phase] = {"wall_s": round(wall, 2), "cpu_s": round(c1 - c0, 2)}
            if phase == "warm":
                row.update(score(label, code, doc, root, p))
                row["peak_rss_mib_so_far"] = round(rss, 1)
        row.setdefault("ok", False)
        rows.append(row)
    if a.json:
        print(json.dumps(rows, indent=1))
    else:
        for r in rows:
            if "error" in r:
                print(r["pair"], "ERROR", r["error"])
                continue
            print("%s %-12s exit %-2s units %-4s missing %d false %d  cold %5.2fs warm %5.2fs cpu %5.2fs  %s" % (
                r["pair"], r["overall"], r["exit"], "ok" if r["units_ok"] else "BAD", len(r["missing_items"]), r["false_claims"], r["cold"]["wall_s"], r["warm"]["wall_s"], r["warm"]["cpu_s"], "ok" if r["ok"] else "MISMATCH"))
    return 0 if all(r["ok"] for r in rows) else 1


if __name__ == "__main__":
    sys.exit(main())
