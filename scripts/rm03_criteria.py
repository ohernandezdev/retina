#!/usr/bin/env python3
"""Strict check of the RM-03 seed-4 acceptance criteria, exactly as frozen in
bench/motion/rm03/README.md ("Regression controls (seed 4) and acceptance criteria", commit
398822f), for both trackers, on the reports of an evaluation (scripts/motion_rm03_eval.py
--seed 4) and, for criterion 6, of a seed-3 evaluation:

    python3 scripts/rm03_criteria.py --seed4 WORK4 [--set4 SET4] [--seed3 WORK3 [--set3 SET3]] [--json OUT]

(SET defaults to WORK/set, where the evaluation generates the set when it is not given --set.)

Every count is over truth rows (pairs whose expectation the renderer exported); nothing is
forgiven. Exit status: 0 every criterion met by both trackers, 1 a criterion not met, 2 bad
input (a report missing or not covering its truth).

1. Pairs whose global expectation is `abstain`: no measured global motion, no measured residual.
2. Still buttons beside a panel (`y-panel*` without `grow`): no false motion, and no measured
   residual over 0.25 px where the global motion is measured.
3. `y-panel66-grow24`: a fitted scale within 0.01 on at least 90 % of its measurable pairs;
   `y-panel55-grow20`: a correct displacement on at least 90 % of its measurable pairs.
4. `y-grow20*` and `y-pulse*`: a correct displacement on at least 90 % of the measurable pairs; a
   region scale only where it is applicable and right (none given where the truth makes it
   inapplicable, none wrong); no measured region or residual row where the expectation is
   `abstain`.
5. `y-pan-smallfg`, `y-scroll-header`, `y-zoom`, `y-slow-pan`: the global motion measured and
   correct on every measurable pair, and no failure of any kind.
6. Seed 3: the default tracker (flow) has no failure; block has at most 5 region scales outside
   0.01 and none off by more than 0.02.
"""
import argparse
import json
import math
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import rm03_score as S  # noqa: E402

METHODS = ["flow", "block"]
STILL_CONTROLS = ["y-pan-smallfg", "y-scroll-header", "y-zoom", "y-slow-pan"]


def need(k, n):
    """At least `k` of `n`, as in 'at least 90 %': ceil(0.9 n)."""
    return math.ceil(k * n - 1e-9)


SETS = {}


def set_of(work):
    return SETS.get(work, os.path.join(work, "set"))


def read(path):
    with open(path) as f:
        return json.load(f)


def load(work, name, method):
    root = set_of(work)
    idx = read(os.path.join(root, "labels", "index.json"))
    c = next(c for c in idx["cases"] if c["case"] == name)
    truth = read(os.path.join(root, c["labels"]))
    path = os.path.join(work, "reports", f"{name}.{method}.json")
    if not os.path.exists(path):
        raise S.ScoreError(f"{name} {method}: no report")
    return read(path), truth, c


def cases(work):
    idx = read(os.path.join(set_of(work), "labels", "index.json"))
    return [c["case"] for c in idx["cases"]]


def region_rows(r, truth, max_side):
    """Per region-row facts for the first region: (pos, expect, measured, displacement correct,
    scale given, scale applicable, scale right, scale status, residual measured, residual)."""
    S.check(r, truth)
    t = S.score(r, truth, max_side)
    w, h = truth["size"]
    wf = min(1.0, max_side / max(w, h))
    rid = truth["regions"][0]["id"]
    obj = truth["regions"][0]["object"]
    by = {p["pos"]: p for p in r["pairs"]}
    out = []
    for tp in truth["pairs"]:
        p = by[tp["pos"]]
        row = next(x for x in p["regions"] if x["id"] == rid)
        ot = tp["objects"].get(obj)
        exp = tp["expect"][rid]
        meas = row["status"] == "measured"
        disp_ok = scale_app = scale_ok = False
        if meas and ot is not None:
            b = row["box"]
            c = [b[0] + b[2] / 2.0, b[1] + b[3] / 2.0]
            dt, de = S.disp(ot, c), row["displacement_px"]
            a = S.angle(de, dt) if S.norm(dt) >= 1.0 else None
            disp_ok = S.norm([de[0] - dt[0], de[1] - dt[1]]) <= S.R_EPE + S.R_EPE_REL * S.norm(dt) and not (a is not None and S.norm(dt) >= S.DIR_MIN and a > S.R_DIR)
            st = S.tscale(ot)
            tb = truth["frames"][tp["pos"]]["objects"][obj]["box"]
            scale_app = st is not None and min(tb[2], tb[3]) * wf >= S.SCALE_MIN_PX and ot.get("visible_min", 1.0) >= S.SCALE_MIN_VISIBLE
            scale_ok = row.get("scale") is not None and st is not None and abs(row["scale"] - st) <= S.R_SCALE
        out.append({"pos": tp["pos"], "expect": exp, "global_expect": tp["expect"]["global"], "measured": meas, "disp_ok": disp_ok,
                    "scale_given": meas and row.get("scale") is not None, "scale_applicable": scale_app, "scale_ok": scale_ok,
                    "scale_status": row.get("scale_status"), "residual_measured": row["residual"]["status"] == "measured",
                    "residual": row["residual"].get("displacement_px"), "global_measured": p["global"]["status"] == "measured"})
    return out, t


def check4(work):
    res = {m: {} for m in METHODS}
    for name in cases(work):
        for m in METHODS:
            r, truth, c = load(work, name, m)
            rows, t = region_rows(r, truth, S.max_side_of(c["cli"]))
            res[m][name] = (rows, t)
    out = {}
    for m in METHODS:
        crit = {}
        # 1.
        ab = [(n, x) for n, (rows, _) in res[m].items() for x in rows if x["global_expect"] == "abstain"]
        bad = [f"{n}@{x['pos']}" for n, x in ab if x["global_measured"] or x["residual_measured"]]
        crit["1"] = {"pairs": len(ab), "violations": len(bad), "examples": bad[:6], "met": not bad}
        # 2.
        fm, big = 0, []
        for n, (rows, t) in res[m].items():
            if n.startswith("y-panel") and "grow" not in n:
                fm += t["regions"].false_motion
                big += [f"{n}@{x['pos']}" for x in rows if x["residual_measured"] and x["global_measured"] and S.norm(x["residual"]) > 0.25]
        crit["2"] = {"false_motion": fm, "residual_over_0_25": len(big), "examples": big[:6], "met": fm == 0 and not big}
        # 3.
        rows = res[m]["y-panel66-grow24"][0]
        meas = [x for x in rows if x["expect"] == "measurable"]
        fitted = sum(1 for x in meas if x["measured"] and x["scale_status"] == "fitted")
        fitted_ok = sum(1 for x in meas if x["measured"] and x["scale_status"] == "fitted" and x["scale_ok"])
        rows20 = res[m]["y-panel55-grow20"][0]
        meas20 = [x for x in rows20 if x["expect"] == "measurable"]
        disp20 = sum(1 for x in meas20 if x["measured"] and x["disp_ok"])
        crit["3"] = {"grow24_measurable": len(meas), "grow24_fitted": fitted, "grow24_fitted_within_0_01": fitted_ok, "grow24_needed": need(0.9, len(meas)),
                     "grow20_measurable": len(meas20), "grow20_displacement_correct": disp20, "grow20_needed": need(0.9, len(meas20)),
                     "met": fitted_ok >= need(0.9, len(meas)) and disp20 >= need(0.9, len(meas20))}
        # 4.
        per, met4 = {}, True
        for n, (rows, t) in sorted(res[m].items()):
            if not (n.startswith("y-grow20") or n.startswith("y-pulse")):
                continue
            meas = [x for x in rows if x["expect"] == "measurable"]
            d = sum(1 for x in meas if x["measured"] and x["disp_ok"])
            given_inapp = sum(1 for x in rows if x["scale_given"] and x["expect"] != "abstain" and not x["scale_applicable"])
            wrong = sum(1 for x in rows if x["scale_given"] and x["expect"] != "abstain" and not x["scale_ok"])
            unknown = sum(1 for x in rows if x["measured"] and x["expect"] != "abstain" and x["scale_applicable"] and not x["scale_given"])
            mwa = sum(1 for x in rows if x["expect"] == "abstain" and x["measured"])
            res_mwa = t["residual"].outcomes["measured_when_abstain"]
            ok = (not meas or d >= need(0.9, len(meas))) and given_inapp == 0 and wrong == 0 and mwa == 0 and res_mwa == 0
            met4 &= ok
            per[n] = {"measurable": len(meas), "displacement_correct": d, "needed": need(0.9, len(meas)), "scale_given_where_inapplicable": given_inapp,
                      "scale_wrong": wrong, "scale_unknown_where_applicable": unknown, "measured_where_abstain": mwa, "residual_measured_where_abstain": res_mwa, "met": ok}
        crit["4"] = {"cases": per, "met": met4}
        # 5.
        per5, met5 = {}, True
        for n in STILL_CONTROLS:
            t = res[m][n][1]
            g = t["global"]
            fails = sum(t[k].failures() for k in S.KINDS)
            ok = g.correct_measurable == g.measurable and fails == 0
            met5 &= ok
            per5[n] = {"global_correct": g.correct_measurable, "global_measurable": g.measurable, "failures": fails, "met": ok}
        crit["5"] = {"cases": per5, "met": met5}
        out[m] = crit
    return out


def check3(work):
    out = {}
    tallies = {m: {k: S.Tally(k) for k in S.KINDS} for m in METHODS}
    errs = []
    for name in cases(work):
        for m in METHODS:
            r, truth, c = load(work, name, m)
            t = S.score(r, truth, S.max_side_of(c["cli"]))
            for k in S.KINDS:
                tallies[m][k].merge(t[k])
            if m == "block":
                errs += t["regions"].scale_err
    flow_fail = sum(tallies["flow"][k].failures() for k in S.KINDS)
    wrong = [e for e in errs if e > S.R_SCALE]
    out["flow"] = {"6": {"failures": flow_fail, "met": flow_fail == 0}}
    out["block"] = {"6": {"region_scales_outside_0_01": len(wrong), "max_error": round(max(errs), 4) if errs else None,
                          "met": len(wrong) <= 5 and all(e <= 2 * S.R_SCALE for e in errs)}}
    return out


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--seed4", required=True)
    ap.add_argument("--set4")
    ap.add_argument("--seed3")
    ap.add_argument("--set3")
    ap.add_argument("--json")
    a = ap.parse_args(argv)
    if a.set4:
        SETS[a.seed4] = a.set4
    if a.seed3 and a.set3:
        SETS[a.seed3] = a.set3
    try:
        res = check4(a.seed4)
        if a.seed3:
            for m, v in check3(a.seed3).items():
                res[m].update(v)
    except (S.ScoreError, KeyError, StopIteration, FileNotFoundError) as e:
        print(f"bad input: {e}", file=sys.stderr)
        return 2
    unmet = []
    for m in METHODS:
        for k in sorted(res[m]):
            v = res[m][k]
            line = json.dumps({kk: vv for kk, vv in v.items() if kk != "cases"})
            print(f"{m} criterion {k}: {'met' if v['met'] else 'NOT MET'} {line}")
            for n, cv in v.get("cases", {}).items():
                if not cv["met"]:
                    print(f"    {n}: {json.dumps(cv)}")
            if not v["met"]:
                unmet.append(f"{m} {k}")
    if a.json:
        with open(a.json, "w") as f:
            json.dump(res, f, indent=1)
    print("UNMET: " + (", ".join(unmet) if unmet else "none"))
    return 1 if unmet else 0


if __name__ == "__main__":
    sys.exit(main())
