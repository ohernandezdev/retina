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


def score(label, code, doc):
    exp = label["expected"]
    units = {p["unit"]: p["outcome"] for p in doc.get("pairs", [])}
    bad = [u["unit"] for u in exp["units"] if units.get(u["unit"]) != u["outcome"]]
    want = {(i["unit"], i["class"], i["outcome"]) for i in exp.get("items", [])}
    got = [(p["unit"], i["class"], i["outcome"]) for p in doc.get("pairs", []) for i in p["items"]]
    false_claims = [g for g in got if g[2] in ("fixed", "new_regression") and g not in want]
    return {"overall": doc.get("outcome"), "exit": code, "units_ok": not bad, "bad_units": bad,
            "false_claims": len(false_claims), "ok": doc.get("outcome") == exp["overall"] and code == exp["exit"] and not bad and not false_claims}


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
                row.update(score(label, code, doc))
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
            print("%s %-12s exit %-2s units %-4s false %d  cold %5.2fs warm %5.2fs cpu %5.2fs  %s" % (
                r["pair"], r["overall"], r["exit"], "ok" if r["units_ok"] else "BAD", r["false_claims"], r["cold"]["wall_s"], r["warm"]["wall_s"], r["warm"]["cpu_s"], "ok" if r["ok"] else "MISMATCH"))
    return 0 if all(r["ok"] for r in rows) else 1


if __name__ == "__main__":
    sys.exit(main())
