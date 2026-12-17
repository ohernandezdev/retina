#!/usr/bin/env python3
"""Evaluate `retina motion regions` (RM-03) on the synthetic scenes against their exported truth.

Generates the motion-rm03 set with the build under test (unless --set names one), runs both
trackers on every scene in matched serial order (one untimed warm-up each, then block, flow,
flow, block per repetition), checks that repeated runs give identical reports, scores every
estimate with the tolerances of bench/motion/rm03/README.md, and prints raw counts and error
distributions per scene, time and memory, and the default the README's rule picks.

    python3 scripts/motion_rm03_eval.py --retina BUILD --work DIR [--set DIR] [--reps 2] \
        [--seed 1|2] [--cases a,b] [--methods block,flow]

Everything is written under DIR (which must not exist or be empty): the set, every report and
results.json. The estimator never gets a label: it gets the session (or video) and the region
ids with their roles; the labels are read here, after the runs.

Exit status: 0 done, 1 a failed or nondeterministic run, 2 bad arguments."""
import argparse
import json
import math
import os
import statistics
import subprocess
import sys
import time

# Tolerances (bench/motion/rm03/README.md), fixed before the first evaluation.
G_EPE, G_EPE_REL, G_SCALE, G_DIR, DIR_MIN = 0.25, 0.02, 0.002, 5.0, 2.0
R_EPE, R_EPE_REL, R_SCALE, R_DIR = 0.5, 0.05, 0.01, 10.0
RES_EPE, RES_REL = 0.6, 0.05
D_EPE, D_REL, D_SCALE = 0.75, 0.05, 0.015
VIS_TOL = 0.25
STILL_D, STILL_S_REGION, STILL_S_GLOBAL = 0.5, 0.005, 0.002


def run(argv, timeout):
    """Runs argv; returns (code, stdout, wall s, cpu s, max rss MiB) for that process alone."""
    t0 = time.monotonic()
    p = subprocess.Popen(argv, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    out, err = b"", b""
    # Read the pipes while waiting; wait4 gives this child's own usage.
    import threading

    bufs = {}

    def reader(name, f):
        bufs[name] = f.read()

    ts = [threading.Thread(target=reader, args=(n, f)) for n, f in (("out", p.stdout), ("err", p.stderr))]
    for t in ts:
        t.start()
    timer = threading.Timer(timeout, p.kill)
    timer.start()
    _, status, ru = os.wait4(p.pid, 0)
    timer.cancel()
    for t in ts:
        t.join()
    p.returncode = os.waitstatus_to_exitcode(status)
    wall = time.monotonic() - t0
    return p.returncode, bufs.get("out", b"").decode("utf-8", "replace"), bufs.get("err", b"").decode("utf-8", "replace"), wall, ru.ru_utime + ru.ru_stime, ru.ru_maxrss / 1024.0


def strip_timing(r):
    r = json.loads(json.dumps(r))
    r.get("method", {}).pop("seconds", None)
    return r


def sim(d):
    return d["s"], d["t"]


def disp(s, t, c):
    return [(s - 1.0) * c[0] + t[0], (s - 1.0) * c[1] + t[1]]


def norm(v):
    return math.hypot(v[0], v[1])


def angle(a, b):
    if norm(a) < 1e-9 or norm(b) < 1e-9:
        return None
    d = math.degrees(math.atan2(a[1], a[0]) - math.atan2(b[1], b[0]))
    return abs((d + 180.0) % 360.0 - 180.0)


class Tally:
    def __init__(self):
        self.outcomes = {k: 0 for k in ["correct", "inaccurate", "false_confidence", "abstained", "correct_abstention", "either_abstained"]}
        self.epe, self.dir, self.mag, self.scale, self.conf_ok, self.conf_bad, self.vis = [], [], [], [], [], [], []
        self.vis_fail = 0
        self.false_motion = 0
        self.static_measured = 0
        self.measurable = 0
        self.correct_measurable = 0
        self.reasons = {}
        self.fail_examples = []

    def merge(self, o):
        for k in self.outcomes:
            self.outcomes[k] += o.outcomes[k]
        for k in ["epe", "dir", "mag", "scale", "conf_ok", "conf_bad", "vis", "fail_examples"]:
            getattr(self, k).extend(getattr(o, k))
        for k in ["vis_fail", "false_motion", "static_measured", "measurable", "correct_measurable"]:
            setattr(self, k, getattr(self, k) + getattr(o, k))
        for k, v in o.reasons.items():
            self.reasons[k] = self.reasons.get(k, 0) + v

    def json(self):
        def dist(v):
            v = [x for x in v if x is not None]
            if not v:
                return None
            v = sorted(v)
            return {"n": len(v), "median": round(statistics.median(v), 4), "p95": round(v[min(len(v) - 1, int(math.ceil(0.95 * len(v))) - 1)], 4), "max": round(v[-1], 4)}

        c = self.outcomes
        return {
            "outcomes": c,
            "failures": c["inaccurate"] + c["false_confidence"],
            "usable_coverage": round(self.correct_measurable / self.measurable, 4) if self.measurable else None,
            "measurable": self.measurable,
            "endpoint_error_px": dist(self.epe),
            "direction_error_deg": dist(self.dir),
            "magnitude_error_px": dist([abs(x) for x in self.mag]),
            "scale_error": dist(self.scale),
            "confidence_correct": dist(self.conf_ok),
            "confidence_failures": dist(self.conf_bad),
            "visibility_error": dist(self.vis),
            "visibility_failures": self.vis_fail,
            "static_measured": self.static_measured,
            "false_motion": self.false_motion,
            "unmeasured_reasons": self.reasons,
            "failure_examples": self.fail_examples[:5],
        }


def classify(t, expect, measured, ok, conf, label, reasons):
    if measured and ok and expect == "measurable":
        t.correct_measurable += 1
    if measured:
        if expect == "abstain":
            t.outcomes["false_confidence"] += 1
            t.conf_bad.append(conf)
            t.fail_examples.append(label + " (false confidence)")
        elif ok:
            t.outcomes["correct"] += 1
            t.conf_ok.append(conf)
        else:
            t.outcomes["inaccurate"] += 1
            t.conf_bad.append(conf)
            t.fail_examples.append(label)
    else:
        for r in reasons:
            t.reasons[r] = t.reasons.get(r, 0) + 1
        t.outcomes[{"measurable": "abstained", "abstain": "correct_abstention", "either": "either_abstained"}[expect]] += 1
    if expect == "measurable":
        t.measurable += 1


def score(report, truth):
    """Tallies (global, region, residual, differential) for one report."""
    g, rg, rs, df = Tally(), Tally(), Tally(), Tally()
    w, h = truth["size"]
    centre = [w / 2.0, h / 2.0]
    grid = [[w * i / 4.0, h * j / 4.0] for i in range(5) for j in range(5)]
    reg_obj = {r["id"]: r["object"] for r in truth["regions"]}
    pairs = {p["pos"]: p for p in truth["pairs"]}
    frames = truth["frames"]
    for p in report["pairs"]:
        tp = pairs[p["pos"]]
        name = f"{truth['case']}@{p['pos']}"
        # Global.
        gt = tp["global"]
        ge = p["global"]
        expect = tp["expect"]["global"]
        measured = ge["status"] == "measured"
        ok = True
        if measured and gt is not None:
            st, tt = sim(gt)
            se, te = ge["scale"], ge["translation_px"]
            epe = statistics.mean(norm([(se - st) * q[0] + te[0] - tt[0], (se - st) * q[1] + te[1] - tt[1]]) for q in grid)
            dt, de = disp(st, tt, centre), disp(se, te, centre)
            a = angle(de, dt) if norm(dt) >= 1.0 else None
            g.epe.append(epe)
            g.dir.append(a)
            g.mag.append(norm(de) - norm(dt))
            g.scale.append(abs(se - st))
            ok = epe <= G_EPE + G_EPE_REL * norm(dt) and abs(se - st) <= G_SCALE and not (a is not None and norm(dt) >= DIR_MIN and a > G_DIR)
            if st == 1.0 and norm(tt) < 0.01:
                g.static_measured += 1
                if norm(de) > STILL_D or abs(se - 1.0) > STILL_S_GLOBAL:
                    g.false_motion += 1
        classify(g, expect, measured, ok, ge["confidence"], f"{name} global", ge["reasons"])
        # Regions.
        by_id = {r["id"]: r for r in p["regions"]}
        for rid, re in by_id.items():
            obj = reg_obj[rid]
            ot = tp["objects"].get(obj)
            expect = tp["expect"][rid]
            measured = re["status"] == "measured"
            bx = re["box"]
            c = [bx[0] + bx[2] / 2.0, bx[1] + bx[3] / 2.0]
            ok = True
            if measured and ot is not None:
                st, tt = sim(ot)
                dt = disp(st, tt, c)
                de = re["displacement_px"]
                epe = norm([de[0] - dt[0], de[1] - dt[1]])
                a = angle(de, dt) if norm(dt) >= 1.0 else None
                rg.epe.append(epe)
                rg.dir.append(a)
                rg.mag.append(norm(de) - norm(dt))
                rg.scale.append(abs(re["scale"] - st))
                ok = epe <= R_EPE + R_EPE_REL * norm(dt) and abs(re["scale"] - st) <= R_SCALE and not (a is not None and norm(dt) >= DIR_MIN and a > R_DIR)
                if st == 1.0 and norm(tt) < 0.01:
                    rg.static_measured += 1
                    if norm(de) > STILL_D or abs(re["scale"] - 1.0) > STILL_S_REGION:
                        rg.false_motion += 1
                vt = frames[p["pos"]]["objects"][obj]["visible"]
                ve = abs(re["visible_fraction"] - vt)
                rg.vis.append(ve)
                if ve > VIS_TOL:
                    rg.vis_fail += 1
                # Residual.
                res = re["residual"]
                if gt is not None:
                    rt = [dt[0] - disp(*sim(gt), c)[0], dt[1] - disp(*sim(gt), c)[1]]
                    rexp = "measurable" if tp["expect"]["global"] == "measurable" and expect == "measurable" else "either"
                    if res["status"] == "measured":
                        e = norm([res["displacement_px"][0] - rt[0], res["displacement_px"][1] - rt[1]])
                        rs.epe.append(e)
                        classify(rs, rexp, True, e <= RES_EPE + RES_REL * norm(rt), re["confidence"], f"{name} {rid} residual", [])
                    else:
                        classify(rs, rexp, False, False, 0, "", ["global or region not measured"])
                elif res["status"] == "measured":
                    classify(rs, "abstain", True, False, re["confidence"], f"{name} {rid} residual", [])
                else:
                    classify(rs, "abstain", False, False, 0, "", [])
            classify(rg, expect, measured, ok, re["confidence"], f"{name} {rid}", re["reasons"])
        # Differential.
        for d in p.get("differential", []):
            ta, tr = reg_obj[d["target"]], reg_obj[d["reference"]]
            ea, er = tp["expect"][d["target"]], tp["expect"][d["reference"]]
            expect = "measurable" if ea == er == "measurable" else ("abstain" if "abstain" in (ea, er) else "either")
            shown = d["status"] == "shown"
            ok = True
            if shown and tp["objects"].get(ta) and tp["objects"].get(tr):
                ra, rr = by_id[d["target"]], by_id[d["reference"]]
                ca = [ra["box"][0] + ra["box"][2] / 2, ra["box"][1] + ra["box"][3] / 2]
                cr = [rr["box"][0] + rr["box"][2] / 2, rr["box"][1] + rr["box"][3] / 2]
                at, rt = sim(tp["objects"][ta]), sim(tp["objects"][tr])
                da, dr = disp(*at, ca), disp(*rt, cr)
                want = [da[0] - dr[0], da[1] - dr[1]]
                ratio = at[0] / rt[0]
                ok = abs(d["scale_ratio"] - ratio) <= D_SCALE
                df.scale.append(abs(d["scale_ratio"] - ratio))
                if d.get("displacement_px") is not None:
                    e = norm([d["displacement_px"][0] - want[0], d["displacement_px"][1] - want[1]])
                    df.epe.append(e)
                    ok = ok and e <= D_EPE + D_REL * norm(want)
            classify(df, expect, shown, ok, 1.0, f"{name} differential", [d.get("why", ["not shown"])[0] if not shown else ""])
    return g, rg, rs, df


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--retina", required=True)
    ap.add_argument("--work", required=True)
    ap.add_argument("--set", help="an existing motion-rm03 set (default: generate one in WORK)")
    ap.add_argument("--seed", type=int, default=1, help="1: the development set; 2: the held-out variant")
    ap.add_argument("--reps", type=int, default=2)
    ap.add_argument("--cases", help="comma-separated scene names (default: all)")
    ap.add_argument("--methods", default="block,flow")
    ap.add_argument("--timeout", type=float, default=600.0)
    a = ap.parse_args()
    if os.path.exists(a.work) and os.listdir(a.work):
        print(f"{a.work} is not empty", file=sys.stderr)
        return 2
    os.makedirs(a.work, exist_ok=True)
    root = a.set or os.path.join(a.work, "set")
    if not a.set:
        code, out, err, wall, cpu, rss = run([a.retina, "gen", "--scenario", "motion-rm03", "--seed", str(a.seed), "--out", root], a.timeout)
        if code != 0:
            print(err, file=sys.stderr)
            return 1
        print(f"generated the set in {wall:.1f} s")
    index = json.load(open(os.path.join(root, "labels", "index.json")))
    cases = [c for c in index["cases"] if not a.cases or c["case"] in a.cases.split(",")]
    methods = a.methods.split(",")
    os.makedirs(os.path.join(a.work, "reports"))
    results = {"protocol": {"reps": a.reps, "order": "warm-up each, then (block, flow, flow, block) per repetition", "env": {k: os.environ.get(k) for k in ["RETINA_THREADS", "RAYON_NUM_THREADS"]}}, "cases": {}}
    bad = 0
    for c in cases:
        name = c["case"]
        argv = lambda m: [a.retina, "motion", "regions", os.path.join(root, c["input"]), *c["cli"], "--method", m, "--json"]
        runs = {m: [] for m in methods}
        reports = {}
        order = methods + [x for _ in range(a.reps) for x in (methods + methods[::-1])]
        for i, m in enumerate(order):
            code, out, err, wall, cpu, rss = run(argv(m), a.timeout)
            if code != 0:
                print(f"{name} {m}: exit {code}: {err.strip()[:300]}", file=sys.stderr)
                bad += 1
                break
            r = json.loads(out)
            if m not in reports:
                reports[m] = r
                with open(os.path.join(a.work, "reports", f"{name}.{m}.json"), "w") as f:
                    json.dump(r, f)
            elif strip_timing(r) != strip_timing(reports[m]):
                print(f"{name} {m}: a repeated run gave a different report", file=sys.stderr)
                bad += 1
            if i >= len(methods):
                runs[m].append((wall, cpu, rss))
        truth = json.load(open(os.path.join(root, c["labels"])))
        entry = {"size": c["size"], "frames": c["frames"], "methods": {}}
        for m in methods:
            if m not in reports:
                continue
            g, rg, rs, df = score(reports[m], truth)
            pairs = max(1, reports[m]["pairs_total"])
            timing = runs[m]
            entry["methods"][m] = {
                "pairs": reports[m]["pairs_total"],
                "global": g.json(),
                "regions": rg.json(),
                "residual": rs.json(),
                "differential": df.json(),
                "wall_s": round(statistics.median(t[0] for t in timing), 4) if timing else None,
                "cpu_s": round(statistics.median(t[1] for t in timing), 4) if timing else None,
                "cpu_ms_per_pair": round(1000 * statistics.median(t[1] for t in timing) / pairs, 3) if timing else None,
                "estimator_s": reports[m]["method"]["seconds"],
                "max_rss_mib": round(max(t[2] for t in timing), 1) if timing else None,
                "_tallies": (g, rg, rs, df),
            }
        results["cases"][name] = entry

    # Tables.
    def row(t):
        j = t.json()
        o = j["outcomes"]
        e = j["endpoint_error_px"] or {}
        d = j["direction_error_deg"] or {}
        s = j["scale_error"] or {}
        return (
            f"{o['correct']:>4} {o['inaccurate']:>4} {o['false_confidence']:>4} {o['abstained']:>4} {o['correct_abstention']:>4} {o['either_abstained']:>4} "
            f"{e.get('median', '-'):>7} {e.get('p95', '-'):>7} {e.get('max', '-'):>7} {d.get('median', '-'):>6} {d.get('max', '-'):>6} {s.get('max', '-'):>7} "
            f"{j['false_motion']:>3}/{j['static_measured']:<3} {str(j['usable_coverage']):>6}"
        )

    head = "scene                  meth  ok  bad  fc  abs  cab  eab  epe_med epe_p95 epe_max dir_md dir_mx scl_max  fm/st  cover"
    totals = {m: [Tally(), Tally(), Tally(), Tally()] for m in methods}
    for part, idx in [("GLOBAL", 0), ("REGIONS", 1), ("RESIDUAL", 2), ("DIFFERENTIAL", 3)]:
        print(f"\n{part}\n{head}")
        for name, e in results["cases"].items():
            for m, x in e["methods"].items():
                print(f"{name:<22} {m:<5} {row(x['_tallies'][idx])}")
                totals[m][idx].merge(x["_tallies"][idx])
        for m in methods:
            print(f"{'TOTAL':<22} {m:<5} {row(totals[m][idx])}")
    print("\nTIME AND MEMORY (medians of the timed runs)\nscene                  meth  pairs  wall_s  cpu_s  cpu_ms/pair  rss_MiB")
    for name, e in results["cases"].items():
        for m, x in e["methods"].items():
            print(f"{name:<22} {m:<5} {x['pairs']:>5} {x['wall_s']:>7} {x['cpu_s']:>6} {x['cpu_ms_per_pair']:>11} {x['max_rss_mib']:>8}")
    # Visibility.
    print("\nVISIBILITY (regions): median / max abs error, failures")
    for m in methods:
        j = totals[m][1].json()
        print(f"{m:<5} {j['visibility_error']} failures {j['visibility_failures']}")

    # The README's rule.
    summary = {}
    for m in methods:
        t = totals[m]
        scored = sum(sum(x.outcomes.values()) for x in t)
        fails = sum(x.outcomes["inaccurate"] + x.outcomes["false_confidence"] for x in t)
        meas = t[0].measurable + t[1].measurable
        cov = (t[0].correct_measurable + t[1].correct_measurable) / meas if meas else 0.0
        cpu = [x["cpu_ms_per_pair"] for e in results["cases"].values() for mm, x in e["methods"].items() if mm == m and x["cpu_ms_per_pair"] is not None]
        summary[m] = {"scored": scored, "failures": fails, "usable_coverage": round(cov, 4), "median_cpu_ms_per_pair": statistics.median(cpu) if cpu else None}
    print("\nDECISION INPUT", json.dumps(summary))
    if len(methods) == 2:
        a_, b_ = methods
        sa, sb = summary[a_], summary[b_]
        n = max(sa["scored"], sb["scored"], 1)
        if abs(sa["failures"] - sb["failures"]) > 0.02 * n:
            pick, why = (a_, "fewer failures") if sa["failures"] < sb["failures"] else (b_, "fewer failures")
        elif abs(sa["usable_coverage"] - sb["usable_coverage"]) > 0.02:
            pick, why = (a_, "more coverage") if sa["usable_coverage"] > sb["usable_coverage"] else (b_, "more coverage")
        else:
            pick, why = (a_, "less CPU per pair") if (sa["median_cpu_ms_per_pair"] or 0) < (sb["median_cpu_ms_per_pair"] or 0) else (b_, "less CPU per pair")
        print(f"DEFAULT BY THE RULE: {pick} ({why})")
        results["decision"] = {"pick": pick, "why": why, "inputs": summary}
    for e in results["cases"].values():
        for x in e["methods"].values():
            g, rg, rs, df = x.pop("_tallies")
            x["global"], x["regions"], x["residual"], x["differential"] = g.json(), rg.json(), rs.json(), df.json()
    results["totals"] = {m: {k: t.json() for k, t in zip(["global", "regions", "residual", "differential"], totals[m])} for m in methods}
    with open(os.path.join(a.work, "results.json"), "w") as f:
        json.dump(results, f, indent=1)
    print(f"\nresults: {os.path.join(a.work, 'results.json')}")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
