#!/usr/bin/env python3
"""Score `retina motion track` reports (RM-04) against the truth of the motion-rm04 scenes.

The rules are those of bench/motion/rm04/README.md ("Matching rules", "Failures"), fixed before
the detector was tuned. Every count walks the truth for its denominators: a truth event is
detected, missed or abstained on; a predicted candidate is matched to at most one truth event,
and every candidate left over is a false positive (a second candidate for one truth event is a
duplicate). The labels are read here only, after the runs.

    python3 scripts/rm04_score.py REPORT.json LABELS.json   # prints the case's tallies as JSON
"""
import json
import sys

# Scored event classes, and the start tolerance of each, in frames.
CLASSES = {
    "cut": 1,
    "dissolve": 2,
    "flash": 1,
    "position_jump": 1,
    "scale_jump": 1,
    "transient_gap": 1,
    "disappearance": 1,
    "reappearance": 1,
    "content_change": 1,
    "timing_gap": 1,
    "occlusion": 3,
    "layer_lag": None,
}
LAG_TOLERANCE_FRAMES = 0.5
MIN_IOU = 0.3
# Truth visibility under which a region is not observable at a frame.
BLIND = 0.05
FABRICATED = 0.2


class ScoreError(Exception):
    pass


def iou(a, b):
    if a is None or b is None:
        return 0.0
    x0, y0 = max(a[0], b[0]), max(a[1], b[1])
    x1, y1 = min(a[0] + a[2], b[0] + b[2]), min(a[1] + a[3], b[1] + b[3])
    inter = max(0.0, x1 - x0) * max(0.0, y1 - y0)
    union = a[2] * a[3] + b[2] * b[3] - inter
    return inter / union if union > 0 else 0.0


def pts_s(truth, k):
    ms = truth["media_ms"]
    return ms[min(max(k, 0), len(ms) - 1)] / 1000.0


def same_target(p, t):
    if t["class"] == "layer_lag":
        return p.get("leader") == t["leader"] and p.get("follower") == t["follower"]
    return p.get("scope") == t["scope"] and (t["scope"] == "global" or p.get("region") == t["region"])


def matches(p, t, truth):
    """(ok, frame error, iou) of candidate p against truth event t."""
    if p.get("class") != t["class"] or not same_target(p, t):
        return False, None, None
    if t["class"] == "layer_lag":
        lag = p.get("lag_frames")
        ok = lag is not None and abs(lag - t["lag_frames"]) <= LAG_TOLERANCE_FRAMES
        return ok, (lag - t["lag_frames"]) if lag is not None else None, None
    if t["class"] == "flash" and p.get("direction") != t.get("direction"):
        return False, None, None
    fr = p.get("frames") or [None, None]
    if fr[0] is None:
        return False, None, None
    err = fr[0] - t["first"]
    if abs(err) > CLASSES[t["class"]]:
        return False, err, None
    if t["scope"] == "region":
        j = iou(p.get("box"), t.get("box"))
        if j < MIN_IOU:
            return False, err, j
        return True, err, j
    return True, err, None


def covers(u, t):
    """An undetermined entry abstains on truth event t: same class (or none given), same region
    (or global), and its frames overlap the truth's within the class tolerance."""
    if u.get("class") not in (None, t["class"]):
        return False
    if t["class"] == "layer_lag":
        return u.get("region") in (t["leader"], t["follower"])
    if t["scope"] == "region" and u.get("region") != t["region"]:
        return False
    if t["scope"] == "global" and u.get("scope") not in (None, "global"):
        return False
    fr = u.get("frames") or [None, None]
    if fr[0] is None:
        return False
    tol = CLASSES[t["class"]]
    return fr[0] <= t["end"] + tol and fr[1] >= t["first"] - tol


def association_outcome(p, t):
    """correct, ambiguous_ok, missed, or unearned (a failure) for a matched event with a truth
    association expectation."""
    exp = t.get("association")
    if not exp:
        return None
    a = p.get("association") or {}
    st = a.get("status")
    cands = set(a.get("candidates") or ([a["run"]] if a.get("run") else []))
    if exp["expect"] == "none":
        return "unearned" if st in ("run", "ambiguous") or cands else "correct"
    allowed = set(exp.get("allowed", []))
    if st == "run":
        if exp["expect"] == "ambiguous":
            return "unearned"
        return "correct" if a.get("run") in exp.get("required", []) else "unearned"
    if st == "ambiguous":
        if not cands <= allowed:
            return "unearned"
        if exp["expect"] == "ambiguous":
            return "correct"
        return "ambiguous_ok" if set(exp.get("required", [])) <= cands else "unearned"
    return "missed"


def score(report, truth):
    """Tallies for one case. Raises ScoreError on a report that cannot be scored."""
    if report.get("command") != "motion track":
        raise ScoreError("not a motion track report")
    if report.get("measured") is not True:
        raise ScoreError("the report measured nothing")
    if report.get("events_listed") != report.get("events_total"):
        raise ScoreError("the report lists only part of its events")
    events = report.get("events", [])
    cands = [e for e in events if e.get("status") == "candidate" and e.get("class") in CLASSES]
    undet = [e for e in events if e.get("status") == "undetermined"]
    truths = truth["events"]
    out = {
        "case": truth["case"],
        "category": truth["category"],
        "classes": {c: {"truth": 0, "detected": 0, "missed": 0, "abstained": 0, "false_positive": 0, "duplicate": 0} for c in CLASSES},
        "abstain_truth": {"truth": 0, "correct_abstention": 0, "claimed": 0},
        "localization": [],
        "false_positives": [],
        "failures": [],
        "associations": {"correct": 0, "ambiguous_ok": 0, "missed": 0, "unearned": 0},
        "releases": {"truth": 0, "correct": 0, "wrong": []},
        "claims": {"truth": 0, "correct": 0, "wrong": []},
    }
    used = [False] * len(cands)
    for t in truths:
        if t["class"] not in CLASSES:
            continue
        if t.get("abstain"):
            out["abstain_truth"]["truth"] += 1
            hit = [i for i, p in enumerate(cands) if matches(p, t, truth)[0]]
            for i in hit:
                used[i] = True
            if hit:
                out["abstain_truth"]["claimed"] += 1
                out["failures"].append({"kind": "unearned_identity", "class": t["class"], "first": t["first"], "why": t.get("why")})
            else:
                out["abstain_truth"]["correct_abstention"] += 1
            continue
        c = out["classes"][t["class"]]
        c["truth"] += 1
        best = None
        for i, p in enumerate(cands):
            if used[i]:
                continue
            ok, err, j = matches(p, t, truth)
            if ok:
                key = (abs(err), -(j or 0.0))
                if best is None or key < best[0]:
                    best = (key, i, err, j)
        if best is None:
            if any(covers(u, t) for u in undet):
                c["abstained"] += 1
            else:
                c["missed"] += 1
            continue
        _, i, err, j = best
        used[i] = True
        c["detected"] += 1
        p = cands[i]
        loc = {"class": t["class"], "region": t.get("region"), "frame_error": err, "iou": None if j is None else round(j, 4)}
        if t["class"] != "layer_lag":
            loc["time_error_s"] = round((p.get("pts_s") or [pts_s(truth, p["frames"][0])])[0] - pts_s(truth, t["first"]), 6)
        out["localization"].append(loc)
        a = association_outcome(p, t)
        if a:
            out["associations"][a] += 1
            if a == "unearned":
                out["failures"].append({"kind": "unearned_attribution", "class": t["class"], "first": t["first"], "association": p.get("association")})
        # Later candidates that also match this truth event are duplicates.
        for k, q in enumerate(cands):
            if not used[k] and matches(q, t, truth)[0]:
                used[k] = True
                c["duplicate"] += 1
                out["false_positives"].append({"class": q["class"], "region": q.get("region"), "frames": q.get("frames"), "duplicate": True})
    for i, p in enumerate(cands):
        if used[i]:
            continue
        out["classes"][p["class"]]["false_positive"] += 1
        out["false_positives"].append({"class": p["class"], "region": p.get("region"), "frames": p.get("frames"), "duplicate": False})
        # A region claim where the truth holds only a global event of that class at that time.
        for t in truths:
            if t.get("scope") == "global" and t["class"] == p["class"] and p.get("scope") == "region":
                fr = p.get("frames") or [None]
                if fr[0] is not None and abs(fr[0] - t["first"]) <= 1:
                    out["failures"].append({"kind": "unearned_attribution", "class": p["class"], "first": fr[0], "why": "a region was blamed for a global event"})
    # Observations and track pieces against the drawn visibility.
    pf = truth["per_frame"]
    cuts = [t["first"] for t in truths if t["class"] == "cut"]
    tracks = report.get("tracks", {})
    for rid, tr in tracks.items():
        if rid not in pf[0]["regions"]:
            continue
        if tr.get("observations_listed") != tr.get("observations_total"):
            raise ScoreError(f"{rid}: the report lists only part of its observations")
        for o in tr.get("observations", []):
            k = o["pos"]
            if o.get("state") == "visible" and pf[k]["regions"][rid]["visible"] < FABRICATED:
                out["failures"].append({"kind": "fabricated_observation", "region": rid, "pos": k, "true_visible": round(pf[k]["regions"][rid]["visible"], 3)})
        for pc in tr.get("pieces", []):
            a, b = pc["from"], pc["to"]
            blind = [k for k in range(a, b + 1) if pf[k]["regions"][rid]["visible"] < BLIND]
            if blind:
                out["failures"].append({"kind": "continuity_across_blind", "region": rid, "piece": pc.get("piece"), "frames": [a, b], "blind": blind[:5]})
            if any(a < cut <= b for cut in cuts):
                out["failures"].append({"kind": "continuity_across_cut", "region": rid, "piece": pc.get("piece"), "frames": [a, b]})
            if (pc.get("start") or {}).get("reason") == "reacquired" and any(cut <= a for cut in cuts):
                out["failures"].append({"kind": "unearned_identity", "region": rid, "piece": pc.get("piece"), "why": "reacquired after a cut"})
            ab = [t for t in truths if t.get("abstain") and t.get("region") == rid]
            if (pc.get("start") or {}).get("reason") == "reacquired" and any(t["first"] <= a for t in ab):
                out["failures"].append({"kind": "unearned_identity", "region": rid, "piece": pc.get("piece"), "why": "reacquired where identity is not observable"})
    # Release responses.
    rel = {(r.get("region"), r.get("pointer")): r for r in report.get("releases", [])}
    for t in truth.get("releases", []):
        out["releases"]["truth"] += 1
        r = rel.get((t["region"], t["pointer"]))
        got = None if r is None else r.get("status")
        ok = got == t["status"]
        if ok and t["status"] == "returned":
            fr = (r.get("first_return") or {}).get("frame")
            st = (r.get("settle") or {}).get("frame")
            ok = fr is not None and st is not None and abs(fr - t["first_return"]) <= 1 and abs(st - t["settle"]) <= 1
        if ok:
            out["releases"]["correct"] += 1
        else:
            out["releases"]["wrong"].append({"region": t["region"], "pointer": t["pointer"], "truth": t["status"], "got": got,
                                             "first_return": None if r is None else r.get("first_return"), "settle": None if r is None else r.get("settle")})
    # Trace claims checked against pixels.
    cl = {(c.get("region"), c.get("run")): c for c in report.get("claims", [])}
    period = None
    ms = truth["media_ms"]
    if len(ms) > 1:
        period = (ms[-1] - ms[0]) / 1000.0 / (len(ms) - 1)
    for t in truth.get("claims", []):
        out["claims"]["truth"] += 1
        c = cl.get((t["region"], t["run"]))
        got = None if c is None else c.get("status")
        ok = got == t["status"]
        if ok and t["status"] == "visible":
            vs = c.get("visible_s")
            ok = vs is not None and abs(vs - t["visible_s"]) <= period + 0.01
        if ok:
            out["claims"]["correct"] += 1
        else:
            out["claims"]["wrong"].append({"region": t["region"], "run": t["run"], "truth": t["status"], "got": got, "visible_s": None if c is None else c.get("visible_s")})
    return out


def main(argv):
    if len(argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    report = json.load(open(argv[1]))
    truth = json.load(open(argv[2]))
    try:
        print(json.dumps(score(report, truth), sort_keys=True))
    except ScoreError as e:
        print(f"cannot score: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
