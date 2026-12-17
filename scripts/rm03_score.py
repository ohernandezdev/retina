"""Scoring of `retina motion regions` reports (RM-03) against the renderer's exported truth.

Used by scripts/motion_rm03_eval.py and by its controls in scripts/test_scripts.py. Scoring
walks the truth, never the report: every truth pair, every region the scene names, a residual
for every region and a differential for every target when there is a reference. A report that
misses, repeats or adds a pair, a region row, a residual or a differential row, or that lists
fewer pairs than it analysed, is rejected (ScoreError), so a missing row can never improve a
score. The tolerances are those of bench/motion/rm03/README.md.

Aggregation (stated in the README under "Scoring"):

- Each scored item has an expectation from the truth (`measurable`, `either`, `abstain`) and one
  outcome: correct, inaccurate, measured_when_abstain, abstained, correct_abstention or
  either_abstained. `ambiguous` is not measured.
- An item is correct when its displacement (and direction) is within tolerance and its scale,
  when the report gives one and the truth has one, is too. A scale the report leaves unknown
  (null) neither fails nor passes the item: it is counted as `scale_unknown` and the scale
  coverage (scale correct over measurable) does not include it.
- Displacement, scale and visibility are also reported apart: errors, failures and coverage.
- Denominators are fixed by the truth, so they are the same for every tracker.
"""
import math
import statistics

# Tolerances (bench/motion/rm03/README.md), fixed before the first evaluation.
G_EPE, G_EPE_REL, G_SCALE, G_DIR, DIR_MIN = 0.25, 0.02, 0.002, 5.0, 2.0
R_EPE, R_EPE_REL, R_SCALE, R_DIR = 0.5, 0.05, 0.01, 10.0
RES_EPE, RES_REL = 0.6, 0.05
D_EPE, D_REL, D_SCALE = 0.75, 0.05, 0.015
VIS_TOL = 0.25
STILL_D, STILL_S_REGION, STILL_S_GLOBAL = 0.5, 0.005, 0.002

OUTCOMES = ["correct", "inaccurate", "measured_when_abstain", "abstained", "correct_abstention", "either_abstained"]
KINDS = ["global", "regions", "residual", "differential"]


class ScoreError(Exception):
    """The report does not cover the truth exactly."""


def norm(v):
    return math.hypot(v[0], v[1])


def angle(a, b):
    if norm(a) < 1e-9 or norm(b) < 1e-9:
        return None
    d = math.degrees(math.atan2(a[1], a[0]) - math.atan2(b[1], b[0]))
    return abs((d + 180.0) % 360.0 - 180.0)


def apply(o, p):
    """Where the truth transform `o` (s, t, optional 2x2 `a`) takes point p."""
    if o.get("a") is not None:
        a = o["a"]
        return [a[0][0] * p[0] + a[0][1] * p[1] + o["t"][0], a[1][0] * p[0] + a[1][1] * p[1] + o["t"][1]]
    return [o["s"] * p[0] + o["t"][0], o["s"] * p[1] + o["t"][1]]


def disp(o, c):
    q = apply(o, c)
    return [q[0] - c[0], q[1] - c[1]]


def tscale(o):
    """The truth's uniform scale, or None when the transform is not a similarity without rotation."""
    if o.get("a") is not None:
        a = o["a"]
        if abs(a[0][1]) > 1e-9 or abs(a[1][0]) > 1e-9 or abs(a[0][0] - a[1][1]) > 1e-9:
            return None
        return a[0][0]
    return o["s"]


def still(o):
    return tscale(o) == 1.0 and norm(o["t"]) < 0.01


def dist(v):
    v = sorted(x for x in v if x is not None)
    if not v:
        return None
    return {"n": len(v), "median": round(statistics.median(v), 4), "p95": round(v[min(len(v) - 1, int(math.ceil(0.95 * len(v))) - 1)], 4), "max": round(v[-1], 4)}


class Tally:
    def __init__(self):
        self.outcomes = {k: 0 for k in OUTCOMES}
        self.measurable = 0
        self.correct_measurable = 0
        self.epe, self.dir, self.mag, self.scale_err, self.vis = [], [], [], [], []
        self.conf_correct, self.conf_inaccurate, self.conf_when_abstain = [], [], []
        self.disp_fail = self.scale_fail = self.dir_fail = self.vis_fail = 0
        self.disp_ok_measurable = self.scale_ok_measurable = 0
        self.scale_unknown = self.scale_scored = 0
        self.false_motion = self.static_measured = 0
        self.reasons = {}
        self.examples = []

    def merge(self, o):
        for k in OUTCOMES:
            self.outcomes[k] += o.outcomes[k]
        for k in ["epe", "dir", "mag", "scale_err", "vis", "conf_correct", "conf_inaccurate", "conf_when_abstain", "examples"]:
            getattr(self, k).extend(getattr(o, k))
        for k in ["measurable", "correct_measurable", "disp_fail", "scale_fail", "dir_fail", "vis_fail", "disp_ok_measurable", "scale_ok_measurable",
                  "scale_unknown", "scale_scored", "false_motion", "static_measured"]:
            setattr(self, k, getattr(self, k) + getattr(o, k))
        for k, v in o.reasons.items():
            self.reasons[k] = self.reasons.get(k, 0) + v

    def scored(self):
        return sum(self.outcomes.values())

    def failures(self):
        return self.outcomes["inaccurate"] + self.outcomes["measured_when_abstain"]

    def add(self, label, expect, measured, conf, reasons=(), disp_ok=True, dir_ok=True, scale_ok=None):
        """scale_ok: True or False when a scale was scored, None when it was not (unknown or not
        applicable)."""
        if expect not in ("measurable", "either", "abstain"):
            raise ScoreError(f"{label}: unknown expectation {expect!r}")
        ok = disp_ok and dir_ok and scale_ok is not False
        if expect == "measurable":
            self.measurable += 1
        if measured:
            if expect == "abstain":
                self.outcomes["measured_when_abstain"] += 1
                self.conf_when_abstain.append(conf)
                self.examples.append(f"{label} (measured where abstention was required)")
            elif ok:
                self.outcomes["correct"] += 1
                self.conf_correct.append(conf)
            else:
                self.outcomes["inaccurate"] += 1
                self.conf_inaccurate.append(conf)
                self.examples.append(label)
            if expect == "measurable":
                self.correct_measurable += ok
                self.disp_ok_measurable += disp_ok and dir_ok
                self.scale_ok_measurable += scale_ok is True
            if expect != "abstain":
                self.disp_fail += not disp_ok
                self.dir_fail += not dir_ok
                self.scale_fail += scale_ok is False
        else:
            for r in reasons:
                self.reasons[r] = self.reasons.get(r, 0) + 1
            self.outcomes[{"measurable": "abstained", "abstain": "correct_abstention", "either": "either_abstained"}[expect]] += 1

    def json(self):
        c = self.outcomes
        m = self.measurable
        cov = lambda n: round(n / m, 4) if m else None
        return {
            "scored": self.scored(),
            "outcomes": c,
            "failures": self.failures(),
            "measurable": m,
            "usable_coverage": cov(self.correct_measurable),
            "displacement": {"coverage": cov(self.disp_ok_measurable), "failures": self.disp_fail, "direction_failures": self.dir_fail,
                             "endpoint_error_px": dist(self.epe), "direction_error_deg": dist(self.dir), "magnitude_error_px": dist([abs(x) for x in self.mag])},
            "scale": {"coverage": cov(self.scale_ok_measurable), "scored": self.scale_scored, "unknown": self.scale_unknown, "failures": self.scale_fail,
                      "error": dist(self.scale_err)},
            "visibility": {"error": dist(self.vis), "failures": self.vis_fail},
            "confidence": {"correct": dist(self.conf_correct), "inaccurate": dist(self.conf_inaccurate), "measured_when_abstain": dist(self.conf_when_abstain)},
            "static_measured": self.static_measured,
            "false_motion": self.false_motion,
            "unmeasured_reasons": self.reasons,
            "failure_examples": self.examples[:8],
        }


def _num(row, key, label):
    v = row.get(key)
    if v is None:
        raise ScoreError(f"{label}: measured without `{key}`")
    return v


def _unique(rows, key, label):
    seen = {}
    for r in rows:
        k = r.get(key)
        if k in seen:
            raise ScoreError(f"{label}: {key} {k!r} appears twice")
        seen[k] = r
    return seen


def check(report, truth):
    """Raises ScoreError unless the report covers exactly the truth's pairs, regions, residuals and
    differentials."""
    case = truth.get("case", "?")
    tpairs = truth.get("pairs") or []
    if not tpairs:
        raise ScoreError(f"{case}: the truth has no pairs")
    pairs = report.get("pairs")
    if not isinstance(pairs, list) or not pairs:
        raise ScoreError(f"{case}: the report has no pairs")
    if report.get("pairs_total") != len(tpairs) or report.get("pairs_listed") != len(tpairs) or len(pairs) != len(tpairs):
        raise ScoreError(f"{case}: {len(pairs)} pairs listed, pairs_total {report.get('pairs_total')}, pairs_listed {report.get('pairs_listed')}; the truth has {len(tpairs)}")
    by_pos = _unique(pairs, "pos", case)
    want = {p["pos"] for p in tpairs}
    if set(by_pos) != want:
        raise ScoreError(f"{case}: pairs {sorted(set(by_pos) ^ want)[:5]} differ from the truth")
    regions = [r["id"] for r in truth["regions"]]
    targets = [r["id"] for r in truth["regions"] if r["role"] == "target"]
    has_ref = any(r["role"] == "reference" for r in truth["regions"])
    for p in pairs:
        label = f"{case}@{p['pos']}"
        if p.get("next") != p["pos"] + 1:
            raise ScoreError(f"{label}: next is {p.get('next')}")
        if not isinstance(p.get("global"), dict) or p["global"].get("status") not in ("measured", "ambiguous", "unknown"):
            raise ScoreError(f"{label}: no global row")
        rows = _unique(p.get("regions") or [], "id", label)
        if set(rows) != set(regions):
            raise ScoreError(f"{label}: region rows {sorted(rows)} differ from {sorted(regions)}")
        for rid, row in rows.items():
            if row.get("status") not in ("measured", "ambiguous", "unknown"):
                raise ScoreError(f"{label} {rid}: no status")
            if not isinstance(row.get("residual"), dict) or row["residual"].get("status") not in ("measured", "unknown"):
                raise ScoreError(f"{label} {rid}: no residual row")
        diffs = p.get("differential") or []
        if has_ref:
            drows = _unique(diffs, "target", label)
            if set(drows) != set(targets):
                raise ScoreError(f"{label}: differential rows {sorted(drows)} differ from targets {sorted(targets)}")
        elif diffs:
            raise ScoreError(f"{label}: differential rows without a reference")


def _row_vis(row):
    v = row.get("appearance_match", row.get("visible_fraction"))
    return v


def score(report, truth):
    """Tallies {global, regions, residual, differential} for one report."""
    check(report, truth)
    t = {k: Tally() for k in KINDS}
    w, h = truth["size"]
    centre = [w / 2.0, h / 2.0]
    grid = [[w * i / 4.0, h * j / 4.0] for i in range(5) for j in range(5)]
    reg_obj = {r["id"]: r["object"] for r in truth["regions"]}
    role = {r["id"]: r["role"] for r in truth["regions"]}
    ref = next((r["id"] for r in truth["regions"] if r["role"] == "reference"), None)
    by_pos = {p["pos"]: p for p in report["pairs"]}
    frames = truth["frames"]
    case = truth["case"]
    for tp in truth["pairs"]:
        pos = tp["pos"]
        p = by_pos[pos]
        label = f"{case}@{pos}"
        gt, ge = tp["global"], p["global"]
        gexp = tp["expect"]["global"]
        measured = ge["status"] == "measured"
        kw = {}
        if measured and gt is not None:
            se = ge.get("scale")
            te = _num(ge, "translation_px", label + " global")
            st = tscale(gt)
            s_used = 1.0 if se is None else se
            epe = statistics.mean(norm([q[0] * s_used + te[0] - apply(gt, q)[0], q[1] * s_used + te[1] - apply(gt, q)[1]]) for q in grid)
            dt = disp(gt, centre)
            de = [(s_used - 1.0) * centre[0] + te[0], (s_used - 1.0) * centre[1] + te[1]]
            a = angle(de, dt) if norm(dt) >= 1.0 else None
            g = t["global"]
            g.epe.append(epe)
            g.dir.append(a)
            g.mag.append(norm(de) - norm(dt))
            kw["disp_ok"] = epe <= G_EPE + G_EPE_REL * norm(dt)
            kw["dir_ok"] = not (a is not None and norm(dt) >= DIR_MIN and a > G_DIR)
            if se is None or st is None:
                g.scale_unknown += se is None
            else:
                g.scale_scored += 1
                g.scale_err.append(abs(se - st))
                kw["scale_ok"] = abs(se - st) <= G_SCALE
            if still(gt):
                g.static_measured += 1
                if norm(de) > STILL_D or (se is not None and abs(se - 1.0) > STILL_S_GLOBAL):
                    g.false_motion += 1
        t["global"].add(f"{label} global", gexp, measured, ge.get("confidence", 0.0), ge.get("reasons", []), **kw)

        rows = {r["id"]: r for r in p["regions"]}
        for rid, row in rows.items():
            obj = reg_obj[rid]
            ot = tp["objects"].get(obj)
            rexp = tp["expect"][rid]
            measured = row["status"] == "measured"
            kw = {}
            rg = t["regions"]
            c = None
            if measured:
                bx = _num(row, "box", f"{label} {rid}")
                c = [bx[0] + bx[2] / 2.0, bx[1] + bx[3] / 2.0]
            if measured and ot is not None:
                de = _num(row, "displacement_px", f"{label} {rid}")
                dt = disp(ot, c)
                epe = norm([de[0] - dt[0], de[1] - dt[1]])
                a = angle(de, dt) if norm(dt) >= 1.0 else None
                rg.epe.append(epe)
                rg.dir.append(a)
                rg.mag.append(norm(de) - norm(dt))
                kw["disp_ok"] = epe <= R_EPE + R_EPE_REL * norm(dt)
                kw["dir_ok"] = not (a is not None and norm(dt) >= DIR_MIN and a > R_DIR)
                se, st = row.get("scale"), tscale(ot)
                if se is None or st is None:
                    rg.scale_unknown += se is None
                else:
                    rg.scale_scored += 1
                    rg.scale_err.append(abs(se - st))
                    kw["scale_ok"] = abs(se - st) <= R_SCALE
                if still(ot):
                    rg.static_measured += 1
                    if norm(de) > STILL_D or (se is not None and abs(se - 1.0) > STILL_S_REGION):
                        rg.false_motion += 1
                vt = frames[pos]["objects"][obj]["visible"]
                ve = _row_vis(row)
                if ve is not None:
                    rg.vis.append(abs(ve - vt))
                    rg.vis_fail += abs(ve - vt) > VIS_TOL
            rg.add(f"{label} {rid}", rexp, measured, row.get("confidence", 0.0), row.get("reasons", []), **kw)

            # Residual: one per region and pair, expected only where both sides are.
            res = row["residual"]
            if gt is None or ot is None or "abstain" in (gexp, rexp):
                xexp = "abstain"
            elif gexp == rexp == "measurable":
                xexp = "measurable"
            else:
                xexp = "either"
            rmeas = res["status"] == "measured"
            kw = {}
            if rmeas and gt is not None and ot is not None:
                if c is None:
                    raise ScoreError(f"{label} {rid}: a residual is measured for a region that is not")
                rt = [disp(ot, c)[0] - disp(gt, c)[0], disp(ot, c)[1] - disp(gt, c)[1]]
                rd = _num(res, "displacement_px", f"{label} {rid} residual")
                e = norm([rd[0] - rt[0], rd[1] - rt[1]])
                t["residual"].epe.append(e)
                kw["disp_ok"] = e <= RES_EPE + RES_REL * norm(rt)
            t["residual"].add(f"{label} {rid} residual", xexp, rmeas, row.get("confidence", 0.0), [] if rmeas else ["not measured"], **kw)

        # Differential: one per target and pair when there is a reference.
        if ref is not None:
            drows = {d["target"]: d for d in p["differential"]}
            for tid in [r for r in rows if role[r] == "target"]:
                d = drows[tid]
                ea, er = tp["expect"][tid], tp["expect"][ref]
                oa, orf = tp["objects"].get(reg_obj[tid]), tp["objects"].get(reg_obj[ref])
                xexp = "abstain" if ("abstain" in (ea, er) or oa is None or orf is None) else ("measurable" if ea == er == "measurable" else "either")
                shown = d["status"] == "shown"
                kw = {}
                if shown and oa is not None and orf is not None:
                    ra, rr = rows[tid], rows[ref]
                    if ra["status"] != "measured" or rr["status"] != "measured":
                        raise ScoreError(f"{label} {tid}: a differential is shown for regions not both measured")
                    ca = [ra["box"][0] + ra["box"][2] / 2, ra["box"][1] + ra["box"][3] / 2]
                    cr = [rr["box"][0] + rr["box"][2] / 2, rr["box"][1] + rr["box"][3] / 2]
                    dd, sr = d.get("displacement_px"), d.get("scale_ratio")
                    if dd is None and sr is None:
                        raise ScoreError(f"{label} {tid}: a differential is shown with neither a displacement nor a scale ratio")
                    if dd is not None:
                        want = [disp(oa, ca)[0] - disp(orf, cr)[0], disp(oa, ca)[1] - disp(orf, cr)[1]]
                        e = norm([dd[0] - want[0], dd[1] - want[1]])
                        t["differential"].epe.append(e)
                        kw["disp_ok"] = e <= D_EPE + D_REL * norm(want)
                    sa, sb = tscale(oa), tscale(orf)
                    if sr is None or sa is None or sb is None:
                        t["differential"].scale_unknown += sr is None
                    else:
                        t["differential"].scale_scored += 1
                        t["differential"].scale_err.append(abs(sr - sa / sb))
                        kw["scale_ok"] = abs(sr - sa / sb) <= D_SCALE
                t["differential"].add(f"{label} {tid} differential", xexp, shown, 1.0, ["not shown"], **kw)
    if sum(x.scored() for x in t.values()) == 0:
        raise ScoreError(f"{case}: nothing scored")
    return t


def rule(summary, a, b):
    """The predeclared selection rule between trackers a and b (bench/motion/rm03/README.md)."""
    sa, sb = summary[a], summary[b]
    if sa["scored"] != sb["scored"]:
        raise ScoreError(f"the trackers were scored on different denominators ({sa['scored']} and {sb['scored']})")
    n = max(sa["scored"], 1)
    if abs(sa["failures"] - sb["failures"]) > 0.02 * n:
        return (a, "fewer failures") if sa["failures"] < sb["failures"] else (b, "fewer failures")
    if abs(sa["usable_coverage"] - sb["usable_coverage"]) > 0.02:
        return (a, "more coverage") if sa["usable_coverage"] > sb["usable_coverage"] else (b, "more coverage")
    return (a, "less CPU per pair") if sa["median_cpu_ms_per_pair"] < sb["median_cpu_ms_per_pair"] else (b, "less CPU per pair")
