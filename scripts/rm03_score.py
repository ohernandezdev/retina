"""Scoring of `retina motion regions` reports (RM-03) against the renderer's exported truth.

Used by scripts/motion_rm03_eval.py, by its controls in scripts/test_scripts.py, and run as a
command (`python3 scripts/rm03_score.py --truth T --report R [--max-side N]`) by the Rust test
that checks that this scorer and the Rust one agree. Scoring walks the truth, never the report:
every truth pair, every region the scene names, a residual for every region and a differential
for every target when there is a reference. A report that misses, repeats or adds a pair, a
region row, a residual or a differential row, or that lists fewer pairs than it analysed, is
rejected (ScoreError), so a missing row can never improve a score. The tolerances are those of
bench/motion/rm03/README.md; the definitions below are stated there under "Scoring".

Rows and quantities:

- Four kinds of rows: global (one per pair), regions (one per region and pair), residual (one per
  region and pair) and differential (one per target and pair when there is a reference). Each row
  has an expectation from the truth (`measurable`, `either`, `abstain`).
- A row carries quantities: global and regions a displacement (with its direction) and a scale;
  residuals and differentials a displacement and a scale ratio. Each quantity is *applicable*
  or not, by the truth alone:
  - a displacement whenever the truth has the transforms involved; a differential's
    displacement only in a zoom-free pair (the true scales of the target, the reference and the
    background within ZOOM_FREE of 1, and no rotation): under a zoom a displacement depends on
    where it is taken;
  - a global scale whenever the background has a similarity transform;
  - a region scale when the object has a similarity transform, its box at the pair's first
    frame is at least SCALE_MIN_PX working pixels on its shorter side (working pixels: media
    pixels times min(1, max_side / longer side)), and at least SCALE_MIN_VISIBLE of it is visible
    on both frames (below that the label policy itself only says `either`);
  - a residual's scale ratio when the region scale and the global scale are both applicable;
  - a differential's scale ratio when both regions' scales are applicable.
- A measured row's quantity is `correct` or `wrong` when the report gives it (even where it is not
  applicable: a value given is judged), `unknown` when it is applicable and the report leaves it
  null, and `inapplicable` otherwise (also when the truth cannot judge a given value: a rotation
  has no uniform scale).
- Outcomes of a measured row whose expectation is `measurable` or `either`: `inaccurate` when a
  quantity is wrong; else `incomplete` when an applicable quantity is unknown; else `correct`.
  Measured where the expectation is `abstain`: `measured_when_abstain`. Not measured:
  `abstained` (measurable), `correct_abstention` (abstain) or `either_abstained` (either).
  `ambiguous` and a differential that is not `shown` count as not measured.
- Failures = inaccurate + incomplete + measured_when_abstain. An applicable quantity left unknown
  is therefore never better than a wrong one, while a row the tracker declines to measure
  (an honest abstention) is not a failure.
- Usable coverage = correct rows / measurable rows. Quantity coverage = rows whose quantity is
  correct / measurable rows where it is applicable.
- The decision inputs (scripts/motion_rm03_eval.py) sum all four kinds: failures over every
  scored row, usable coverage over every measurable row.
- Denominators are fixed by the truth, so they are the same for every tracker.
"""
import argparse
import json
import math
import statistics
import sys

# Tolerances (bench/motion/rm03/README.md), fixed before the first evaluation.
G_EPE, G_EPE_REL, G_SCALE, G_DIR, DIR_MIN = 0.25, 0.02, 0.002, 5.0, 2.0
R_EPE, R_EPE_REL, R_SCALE, R_DIR = 0.5, 0.05, 0.01, 10.0
RES_EPE, RES_REL = 0.6, 0.05
D_EPE, D_REL, D_SCALE = 0.75, 0.05, 0.015
VIS_TOL = 0.25
STILL_D, STILL_S_REGION, STILL_S_GLOBAL = 0.5, 0.005, 0.002
# Added with the review of 13caf3f, before any of its fixes was evaluated:
# a residual's scale ratio is a region scale over a global scale, each within its own
# tolerance, so the ratio's error is at most about the sum (both scales are near 1);
RES_SCALE = R_SCALE + G_SCALE
# a region scale is applicable from a box of 24 working pixels (the documented minimum: its
# points then spread about 6 px from their centre); a pair is zoom-free within 0.002.
SCALE_MIN_PX = 24.0
SCALE_MIN_VISIBLE = 0.6
ZOOM_FREE = 0.002
DEFAULT_MAX_SIDE = 1920

OUTCOMES = ["correct", "inaccurate", "incomplete", "measured_when_abstain", "abstained", "correct_abstention", "either_abstained"]
KINDS = ["global", "regions", "residual", "differential"]
QUANTITIES = {"global": ["displacement", "scale"], "regions": ["displacement", "scale"], "residual": ["displacement", "scale_ratio"],
              "differential": ["displacement", "scale_ratio"]}
STATES = ["correct", "wrong", "unknown", "inapplicable"]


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


def max_side_of(cli):
    """The --max-side a case's command line gives, or the default."""
    cli = list(cli or [])
    for i, x in enumerate(cli[:-1]):
        if x == "--max-side":
            return int(cli[i + 1])
    return DEFAULT_MAX_SIDE


def dist(v):
    v = sorted(x for x in v if x is not None)
    if not v:
        return None
    return {"n": len(v), "median": round(statistics.median(v), 4), "p95": round(v[min(len(v) - 1, int(math.ceil(0.95 * len(v))) - 1)], 4), "max": round(v[-1], 4)}


class Tally:
    def __init__(self, kind):
        if kind not in QUANTITIES:
            raise ValueError(kind)
        self.kind = kind
        self.outcomes = {k: 0 for k in OUTCOMES}
        self.measurable = 0
        self.correct_measurable = 0
        # Per quantity: its states on measured rows that are not `abstain`, and its coverage
        # (correct over measurable rows where it is applicable).
        self.q = {n: {**{s: 0 for s in STATES}, "applicable_measurable": 0, "correct_measurable": 0} for n in QUANTITIES[kind]}
        self.epe, self.dir, self.mag, self.scale_err, self.vis = [], [], [], [], []
        self.conf_correct, self.conf_inaccurate, self.conf_incomplete, self.conf_when_abstain = [], [], [], []
        self.dir_fail = self.vis_fail = 0
        self.false_motion = self.static_measured = 0
        self.reasons = {}
        self.examples = []

    def merge(self, o):
        for k in OUTCOMES:
            self.outcomes[k] += o.outcomes[k]
        for n, d in o.q.items():
            for k, v in d.items():
                self.q[n][k] += v
        for k in ["epe", "dir", "mag", "scale_err", "vis", "conf_correct", "conf_inaccurate", "conf_incomplete", "conf_when_abstain", "examples"]:
            getattr(self, k).extend(getattr(o, k))
        for k in ["measurable", "correct_measurable", "dir_fail", "vis_fail", "false_motion", "static_measured"]:
            setattr(self, k, getattr(self, k) + getattr(o, k))
        for k, v in o.reasons.items():
            self.reasons[k] = self.reasons.get(k, 0) + v

    def scored(self):
        return sum(self.outcomes.values())

    def failures(self):
        return self.outcomes["inaccurate"] + self.outcomes["incomplete"] + self.outcomes["measured_when_abstain"]

    def add(self, label, expect, measured, conf, reasons=(), q=None):
        """q: quantity name -> (applicable, state); the state is one of STATES when the row is
        measured, and ignored otherwise."""
        if expect not in ("measurable", "either", "abstain"):
            raise ScoreError(f"{label}: unknown expectation {expect!r}")
        q = q or {}
        if set(q) != set(self.q):
            raise ValueError(f"{label}: quantities {sorted(q)}")
        if expect == "measurable":
            self.measurable += 1
            for n, (app, _) in q.items():
                self.q[n]["applicable_measurable"] += bool(app)
        if not measured:
            for r in reasons:
                self.reasons[r] = self.reasons.get(r, 0) + 1
            self.outcomes[{"measurable": "abstained", "abstain": "correct_abstention", "either": "either_abstained"}[expect]] += 1
            return
        if expect == "abstain":
            self.outcomes["measured_when_abstain"] += 1
            self.conf_when_abstain.append(conf)
            self.examples.append(f"{label} (measured where abstention was required)")
            return
        states = {n: st for n, (_, st) in q.items()}
        for n, st in states.items():
            if st not in STATES:
                raise ValueError(f"{label}: {n} state {st!r}")
            self.q[n][st] += 1
            if expect == "measurable" and st == "correct" and q[n][0]:
                self.q[n]["correct_measurable"] += 1
        if "wrong" in states.values():
            self.outcomes["inaccurate"] += 1
            self.conf_inaccurate.append(conf)
            self.examples.append(label + " (" + ", ".join(n for n, s in states.items() if s == "wrong") + " wrong)")
        elif "unknown" in states.values():
            self.outcomes["incomplete"] += 1
            self.conf_incomplete.append(conf)
            self.examples.append(label + " (" + ", ".join(n for n, s in states.items() if s == "unknown") + " unknown)")
        else:
            self.outcomes["correct"] += 1
            self.conf_correct.append(conf)
            if expect == "measurable":
                self.correct_measurable += 1

    def json(self):
        m = self.measurable
        cov = lambda n, d: round(n / d, 4) if d else None
        quantities = {n: {**{s: d[s] for s in STATES}, "applicable_measurable": d["applicable_measurable"],
                          "coverage": cov(d["correct_measurable"], d["applicable_measurable"])} for n, d in self.q.items()}
        first, second = QUANTITIES[self.kind]
        return {
            "scored": self.scored(),
            "outcomes": self.outcomes,
            "failures": self.failures(),
            "measurable": m,
            "correct_measurable": self.correct_measurable,
            "usable_coverage": cov(self.correct_measurable, m),
            "quantities": quantities,
            "displacement": {"coverage": quantities[first]["coverage"], "failures": quantities[first]["wrong"], "direction_failures": self.dir_fail,
                             "endpoint_error_px": dist(self.epe), "direction_error_deg": dist(self.dir), "magnitude_error_px": dist([abs(x) for x in self.mag])},
            "scale": {**quantities[second], "error": dist(self.scale_err)},
            "visibility": {"error": dist(self.vis), "failures": self.vis_fail},
            "confidence": {"correct": dist(self.conf_correct), "inaccurate": dist(self.conf_inaccurate), "incomplete": dist(self.conf_incomplete),
                           "measured_when_abstain": dist(self.conf_when_abstain)},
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
    return row.get("appearance_match", row.get("visible_fraction"))


def _state(applicable, value, ok):
    """The state of one quantity of a measured row: `ok` is whether a given value is within
    tolerance, or None when the truth cannot judge it."""
    if value is None:
        return "unknown" if applicable else "inapplicable"
    if ok is None:
        return "inapplicable"
    return "correct" if ok else "wrong"


def score(report, truth, max_side=DEFAULT_MAX_SIDE):
    """Tallies {global, regions, residual, differential} for one report. `max_side` is the
    case's --max-side (working pixels decide whether a region scale is applicable)."""
    check(report, truth)
    t = {k: Tally(k) for k in KINDS}
    w, h = truth["size"]
    wf = min(1.0, max_side / max(w, h))
    centre = [w / 2.0, h / 2.0]
    grid = [[w * i / 4.0, h * j / 4.0] for i in range(5) for j in range(5)]
    reg_obj = {r["id"]: r["object"] for r in truth["regions"]}
    role = {r["id"]: r["role"] for r in truth["regions"]}
    ref = next((r["id"] for r in truth["regions"] if r["role"] == "reference"), None)
    by_pos = {p["pos"]: p for p in report["pairs"]}
    frames = truth["frames"]
    case = truth["case"]

    def scale_applicable(obj, ot, pos):
        if ot is None or tscale(ot) is None:
            return False
        b = frames[pos]["objects"][obj]["box"]
        return min(b[2], b[3]) * wf >= SCALE_MIN_PX and ot.get("visible_min", 1.0) >= SCALE_MIN_VISIBLE

    for tp in truth["pairs"]:
        pos = tp["pos"]
        p = by_pos[pos]
        label = f"{case}@{pos}"
        gt, ge = tp["global"], p["global"]
        gexp = tp["expect"]["global"]
        measured = ge["status"] == "measured"
        g_scale_app = gt is not None and tscale(gt) is not None
        q = {"displacement": (gt is not None, "inapplicable"), "scale": (g_scale_app, "inapplicable")}
        if measured and gt is not None:
            se = ge.get("scale")
            te = _num(ge, "translation_px", label + " global")
            st = tscale(gt)
            s_used = 1.0 if se is None else se
            epe = statistics.mean(norm([x[0] * s_used + te[0] - apply(gt, x)[0], x[1] * s_used + te[1] - apply(gt, x)[1]]) for x in grid)
            dt = disp(gt, centre)
            de = [(s_used - 1.0) * centre[0] + te[0], (s_used - 1.0) * centre[1] + te[1]]
            a = angle(de, dt) if norm(dt) >= 1.0 else None
            g = t["global"]
            g.epe.append(epe)
            g.dir.append(a)
            g.mag.append(norm(de) - norm(dt))
            dir_ok = not (a is not None and norm(dt) >= DIR_MIN and a > G_DIR)
            g.dir_fail += not dir_ok
            q["displacement"] = (True, _state(True, te, epe <= G_EPE + G_EPE_REL * norm(dt) and dir_ok))
            sok = None
            if se is not None and st is not None:
                g.scale_err.append(abs(se - st))
                sok = abs(se - st) <= G_SCALE
            q["scale"] = (g_scale_app, _state(g_scale_app, se, sok))
            if still(gt):
                g.static_measured += 1
                if norm(de) > STILL_D or (se is not None and abs(se - 1.0) > STILL_S_GLOBAL):
                    g.false_motion += 1
        t["global"].add(f"{label} global", gexp, measured, ge.get("confidence", 0.0), ge.get("reasons", []), q)

        rows = {r["id"]: r for r in p["regions"]}
        rscale_app = {}
        for rid, row in rows.items():
            obj = reg_obj[rid]
            ot = tp["objects"].get(obj)
            rexp = tp["expect"][rid]
            measured = row["status"] == "measured"
            s_app = scale_applicable(obj, ot, pos)
            rscale_app[rid] = s_app
            q = {"displacement": (ot is not None, "inapplicable"), "scale": (s_app, "inapplicable")}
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
                dir_ok = not (a is not None and norm(dt) >= DIR_MIN and a > R_DIR)
                rg.dir_fail += not dir_ok
                q["displacement"] = (True, _state(True, de, epe <= R_EPE + R_EPE_REL * norm(dt) and dir_ok))
                se, st = row.get("scale"), tscale(ot)
                sok = None
                if se is not None and st is not None:
                    rg.scale_err.append(abs(se - st))
                    sok = abs(se - st) <= R_SCALE
                q["scale"] = (s_app, _state(s_app, se, sok))
                if still(ot):
                    rg.static_measured += 1
                    if norm(de) > STILL_D or (se is not None and abs(se - 1.0) > STILL_S_REGION):
                        rg.false_motion += 1
                vt = frames[pos]["objects"][obj]["visible"]
                ve = _row_vis(row)
                if ve is not None:
                    rg.vis.append(abs(ve - vt))
                    rg.vis_fail += abs(ve - vt) > VIS_TOL
            rg.add(f"{label} {rid}", rexp, measured, row.get("confidence", 0.0), row.get("reasons", []), q)

            # Residual: one per region and pair, expected only where both sides are.
            res = row["residual"]
            if gt is None or ot is None or "abstain" in (gexp, rexp):
                xexp = "abstain"
            elif gexp == rexp == "measurable":
                xexp = "measurable"
            else:
                xexp = "either"
            rmeas = res["status"] == "measured"
            both = gt is not None and ot is not None
            ratio_app = both and s_app and g_scale_app
            q = {"displacement": (both, "inapplicable"), "scale_ratio": (ratio_app, "inapplicable")}
            if rmeas and c is None:
                raise ScoreError(f"{label} {rid}: a residual is measured for a region that is not")
            if rmeas and both:
                rt = [disp(ot, c)[0] - disp(gt, c)[0], disp(ot, c)[1] - disp(gt, c)[1]]
                rd = _num(res, "displacement_px", f"{label} {rid} residual")
                e = norm([rd[0] - rt[0], rd[1] - rt[1]])
                t["residual"].epe.append(e)
                q["displacement"] = (True, _state(True, rd, e <= RES_EPE + RES_REL * norm(rt)))
                sr, sa, sg = res.get("scale_ratio"), tscale(ot), tscale(gt)
                sok = None
                if sr is not None and sa is not None and sg is not None:
                    t["residual"].scale_err.append(abs(sr - sa / sg))
                    sok = abs(sr - sa / sg) <= RES_SCALE
                q["scale_ratio"] = (ratio_app, _state(ratio_app, sr, sok))
            t["residual"].add(f"{label} {rid} residual", xexp, rmeas, row.get("confidence", 0.0), [] if rmeas else ["not measured"], q)

        # Differential: one per target and pair when there is a reference.
        if ref is not None:
            drows = {d["target"]: d for d in p["differential"]}
            for tid in [r for r in rows if role[r] == "target"]:
                d = drows[tid]
                ea, er = tp["expect"][tid], tp["expect"][ref]
                oa, orf = tp["objects"].get(reg_obj[tid]), tp["objects"].get(reg_obj[ref])
                xexp = "abstain" if ("abstain" in (ea, er) or oa is None or orf is None) else ("measurable" if ea == er == "measurable" else "either")
                both = oa is not None and orf is not None
                scales = [tscale(x) for x in (oa, orf, gt) if x is not None] if both else []
                zoom_free = both and None not in scales and all(abs(s - 1.0) <= ZOOM_FREE for s in scales)
                ratio_app = both and rscale_app[tid] and rscale_app[ref]
                q = {"displacement": (zoom_free, "inapplicable"), "scale_ratio": (ratio_app, "inapplicable")}
                shown = d["status"] == "shown"
                if shown and both:
                    ra, rr = rows[tid], rows[ref]
                    if ra["status"] != "measured" or rr["status"] != "measured":
                        raise ScoreError(f"{label} {tid}: a differential is shown for regions not both measured")
                    ca = [ra["box"][0] + ra["box"][2] / 2, ra["box"][1] + ra["box"][3] / 2]
                    cr = [rr["box"][0] + rr["box"][2] / 2, rr["box"][1] + rr["box"][3] / 2]
                    dd, sr = d.get("displacement_px"), d.get("scale_ratio")
                    if dd is None and sr is None:
                        raise ScoreError(f"{label} {tid}: a differential is shown with neither a displacement nor a scale ratio")
                    dok = None
                    if dd is not None:
                        want = [disp(oa, ca)[0] - disp(orf, cr)[0], disp(oa, ca)[1] - disp(orf, cr)[1]]
                        e = norm([dd[0] - want[0], dd[1] - want[1]])
                        t["differential"].epe.append(e)
                        dok = e <= D_EPE + D_REL * norm(want)
                    q["displacement"] = (zoom_free, _state(zoom_free, dd, dok))
                    sa, sb = tscale(oa), tscale(orf)
                    sok = None
                    if sr is not None and sa is not None and sb is not None:
                        t["differential"].scale_err.append(abs(sr - sa / sb))
                        sok = abs(sr - sa / sb) <= D_SCALE
                    q["scale_ratio"] = (ratio_app, _state(ratio_app, sr, sok))
                t["differential"].add(f"{label} {tid} differential", xexp, shown, 1.0, ["not shown"], q)
    if sum(x.scored() for x in t.values()) == 0:
        raise ScoreError(f"{case}: nothing scored")
    return t


def decision_inputs(tallies):
    """Failures over every scored row and usable coverage over every measurable row, all four
    kinds together; tallies is {kind: Tally}."""
    scored = sum(tallies[k].scored() for k in KINDS)
    meas = sum(tallies[k].measurable for k in KINDS)
    return {"scored": scored, "failures": sum(tallies[k].failures() for k in KINDS), "measurable": meas,
            "correct_measurable": sum(tallies[k].correct_measurable for k in KINDS),
            "usable_coverage": round(sum(tallies[k].correct_measurable for k in KINDS) / meas, 4) if meas else 0.0}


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


def summary_of(tallies):
    """What the Rust scorer is compared with: per kind, the outcomes, the measurable and correct
    measurable rows, and the quantity states."""
    out = {}
    for k in KINDS:
        j = tallies[k].json()
        out[k] = {"outcomes": j["outcomes"], "measurable": j["measurable"], "correct_measurable": j["correct_measurable"],
                  "quantities": {n: {s: v[s] for s in STATES + ["applicable_measurable"]} for n, v in j["quantities"].items()}}
    return out


def main(argv=None):
    ap = argparse.ArgumentParser(description="Score one RM-03 report against its truth (JSON on stdout).")
    ap.add_argument("--truth", required=True)
    ap.add_argument("--report", required=True)
    ap.add_argument("--max-side", type=int, default=DEFAULT_MAX_SIDE)
    a = ap.parse_args(argv)
    with open(a.truth) as f:
        truth = json.load(f)
    with open(a.report) as f:
        report = json.load(f)
    try:
        t = score(report, truth, a.max_side)
    except ScoreError as e:
        print(json.dumps({"error": str(e)}))
        return 1
    print(json.dumps(summary_of(t), sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
