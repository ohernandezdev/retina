#!/usr/bin/env python3
"""Controls for the repository's scripts, with small shell scripts in place of FFmpeg and
Retina: `python3 scripts/test_scripts.py` (CI runs it in the lint job)."""
import json, os, subprocess, sys, tempfile, unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import release_notes
import speed
import benchmark_tables
import copy
import rm03_score
import rm04_score
import motion_rm05_eval
import motion_consumer


class Benchmark(unittest.TestCase):
    def test_published_tables(self):
        self.assertEqual(benchmark_tables.PAGE.read_text(), benchmark_tables.generate())
        self.assertEqual(benchmark_tables.README.read_text(), benchmark_tables.readme())

    def test_speed_band_uses_unrounded_measurements(self):
        self.assertEqual(benchmark_tables.speed(0.9499), "1.1× faster")
        for ratio in (0.95, 1.05):
            self.assertEqual(benchmark_tables.speed(ratio), "about the same")
        self.assertEqual(benchmark_tables.speed(1.0501), "**5% slower**")


def tool(path, body):
    with open(path, "w") as f:
        f.write("#!/bin/sh\n" + body)
    os.chmod(path, 0o755)


def version(name):
    """What FFmpeg's tools answer to -version."""
    return (f'[ "$1" = -version ] && {{ echo "{name} version 8.0.1 Copyright (c) 2000-2025 the FFmpeg developers"; '
            'echo "libavcodec     62. 11.100"; exit 0; }\n')


class Speed(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="dev space '")
        self.dir = self.tmp.name
        self.bin = os.path.join(self.dir, "bin")
        os.mkdir(self.bin)
        # ffmpeg fails unless it gets the clip's path as one argument.
        self.clip = os.path.join(self.dir, "traffic42.webm")
        open(self.clip, "w").close()
        check = 'for a in "$@"; do [ -e "$a" ] && case "$a" in *traffic42.webm) exit 0;; esac; done; echo "no input" >&2; exit 235\n'
        tool(os.path.join(self.bin, "ffmpeg"), version("ffmpeg") + check)
        tool(os.path.join(self.bin, "retina"), check)
        tool(os.path.join(self.bin, "ffprobe"), version("ffprobe") + "echo 22.0\n")

    def tearDown(self):
        self.tmp.cleanup()

    def run_speed(self, *args):
        env = dict(os.environ, PATH=self.bin + os.pathsep + os.environ["PATH"])
        return subprocess.run([sys.executable, os.path.join(HERE, "speed.py"), "--clips", "av1", "--rows", "seek", "--runs", "1", "--max-load", "0",
                               "--corpus", self.dir, "--out", os.path.join(self.dir, "out put"), "--retina", "retina=" + os.path.join(self.bin, "retina"), *args],
                              capture_output=True, text=True, env=env)

    def test_paths_with_spaces_and_quotes_stay_one_argument(self):
        for row in speed.ROWS:
            argv = speed.arguments(row, **{"in": "/a b/it's.webm", "out": "/o p", "mid": 11.0})
            self.assertIn("/a b/it's.webm", argv)
        r = self.run_speed()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_a_failed_arm_fails_the_run_and_is_kept_in_the_json(self):
        r = self.run_speed("--retina", "broken=/bin/false")
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("broken-none rc 1", r.stderr)
        out = os.path.join(self.dir, "out put")
        self.assertTrue(any(f.endswith(".json") for f in os.listdir(out)))

    def test_missing_input_and_unreadable_duration_are_usage_errors(self):
        self.assertEqual(self.run_speed("--clips", "h264").returncode, 2)
        self.assertEqual(self.run_speed("--rows", "nope").returncode, 2)
        tool(os.path.join(self.bin, "ffprobe"), version("ffprobe") + "echo broken >&2; exit 1\n")
        r = self.run_speed()
        self.assertEqual(r.returncode, 2)
        self.assertIn("no duration", r.stderr)


    def test_retina_under_ffmpegs_name_is_not_a_reference(self):
        tool(os.path.join(self.bin, "ffmpeg"), 'echo "ffmpeg version 8.0-retina-0.8.0 (Retina 0.8.0)"\n')
        r = self.run_speed()
        self.assertEqual(r.returncode, 2)
        self.assertIn("is Retina", r.stderr)
        self.assertIn("PATH=", r.stderr)


class DocCommands(unittest.TestCase):
    def test_relative_paths_work_from_any_directory(self):
        with tempfile.TemporaryDirectory() as d:
            os.makedirs(os.path.join(d, "dev"))
            os.makedirs(os.path.join(d, "elsewhere"))
            for f in ("clip.webm",):
                open(os.path.join(d, "dev", f), "w").close()
            # Succeeds only when it is found through PATH and sees the footage through the links.
            tool(os.path.join(d, "fake"), '[ -e clip.webm ] || { echo "clip.webm: No such file" >&2; exit 1; }\n')
            for footage, retina, work in (("../dev", "../fake", "../work"), (os.path.join(d, "dev"), "../fake", "w2")):
                r = subprocess.run([sys.executable, os.path.join(HERE, "doc_commands.py"), "--footage", footage, "--retina", retina, "--work", work,
                                    "--only", "format=duration"], capture_output=True, text=True, cwd=os.path.join(d, "elsewhere"))
                self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
                self.assertNotIn(" 0 commands", r.stdout)


class Release(unittest.TestCase):
    def test_links_of_the_release_notes_are_absolute_and_exist(self):
        missing = []
        text = release_notes.absolute("[a](../README.md#x) [b](bench/compat-fast.md) [c](https://e.org/) [d](#here) [e](nope.md)", "docs/RELEASE-0.8.0.md", "v1", missing)
        base = release_notes.REPO + "/blob/v1/"
        self.assertEqual(text, f"[a]({base}README.md#x) [b]({base}docs/bench/compat-fast.md) [c](https://e.org/) [d](#here) [e]({base}docs/nope.md)")
        self.assertEqual(missing, ["nope.md"])
        for f in os.listdir(os.path.join(HERE, "..", "docs")):
            if f.startswith("RELEASE-"):
                r = subprocess.run([sys.executable, os.path.join(HERE, "release_notes.py"), os.path.join(HERE, "..", "docs", f), "v0"], capture_output=True, text=True)
                self.assertEqual(r.returncode, 0, r.stderr)
                self.assertNotRegex(r.stdout, r"\]\((?!https?:|#)")

    def test_archives_carry_no_account_name(self):
        with tempfile.TemporaryDirectory() as d:
            open(os.path.join(d, "retina"), "w").close()
            subprocess.run([os.path.join(HERE, "package-tar.sh"), os.path.join(d, "a.tar.gz"), d, "retina"], check=True)
            t = subprocess.run(["tar", "-tvzf", os.path.join(d, "a.tar.gz")], capture_output=True, text=True, check=True).stdout
            self.assertIn(" 0/0 ", t)
            self.assertTrue(t.rstrip().endswith(" retina"))

    def test_a_directory_with_files_is_never_emptied(self):
        with tempfile.TemporaryDirectory() as d:
            os.makedirs(os.path.join(d, "run", "artifacts"))
            os.makedirs(os.path.join(d, "mine"))
            keep = os.path.join(d, "mine", "keep.txt")
            open(keep, "w").close()
            r = subprocess.run([os.path.join(HERE, "release-artifacts.sh"), os.path.join(d, "run"), os.path.join(d, "mine")], capture_output=True, text=True)
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("is not empty", r.stderr)
            self.assertTrue(os.path.exists(keep))


def rm03_truth(n=25, ref=True):
    """A small RM-03 truth: a still background, a target moving 2 px per pair, a still reference."""
    objs = {"a": {"s": 1.0, "t": [2.0, 0.0], "visible_min": 1.0}}
    regions = [{"id": "r1", "object": "a", "role": "target"}]
    if ref:
        objs["b"] = {"s": 1.0, "t": [0.0, 0.0], "visible_min": 1.0}
        regions.append({"id": "r2", "object": "b", "role": "reference"})
    expect = {"global": "measurable", "r1": "measurable"}
    if ref:
        expect["r2"] = "measurable"
    return {
        "case": "toy", "size": [100, 60], "regions": regions,
        "frames": [{"pos": k, "objects": {o: {"visible": 1.0, "box": [10, 10, 30, 30]} for o in objs}} for k in range(n)],
        "pairs": [{"pos": k, "next": k + 1, "global": {"s": 1.0, "t": [0.0, 0.0]}, "objects": copy.deepcopy(objs), "expect": dict(expect)} for k in range(n - 1)],
    }


def rm03_controls():
    with open(os.path.join(HERE, "..", "bench", "motion", "rm03", "scoring-controls.json")) as f:
        return json.load(f)


def pointer_set(doc, ptr, value):
    """Sets the JSON pointer `ptr` (RFC 6901) in doc."""
    parts = [p.replace("~1", "/").replace("~0", "~") for p in ptr.split("/")[1:]]
    for p in parts[:-1]:
        doc = doc[int(p)] if isinstance(doc, list) else doc[p]
    last = parts[-1]
    if isinstance(doc, list):
        doc[int(last)] = value
    else:
        doc[last] = value


def rm03_control_inputs(doc, c):
    truth = copy.deepcopy(doc["truths"][c["truth"]])
    rep = copy.deepcopy(doc["reports"][c["report"]])
    for ptr, v in c["truth_patches"]:
        pointer_set(truth, ptr, v)
    for ptr, v in c["report_patches"]:
        pointer_set(rep, ptr, v)
    return truth, rep


def rm03_report(truth, d=2.0):
    """A report that measures everything in `truth` exactly, the target moving `d` px."""
    ref = any(r["role"] == "reference" for r in truth["regions"])
    pairs = []
    for tp in truth["pairs"]:
        rows = []
        for r in truth["regions"]:
            dd = [d, 0.0] if r["role"] == "target" else [0.0, 0.0]
            rows.append({"id": r["id"], "status": "measured", "reasons": [], "box": [10, 10, 20, 20], "displacement_px": dd, "scale": 1.0,
                         "appearance_match": 1.0, "confidence": 1.0, "residual": {"status": "measured", "displacement_px": dd, "scale_ratio": 1.0}})
        p = {"pos": tp["pos"], "next": tp["pos"] + 1, "global": {"status": "measured", "reasons": [], "scale": 1.0, "translation_px": [0.0, 0.0], "confidence": 1.0}, "regions": rows}
        if ref:
            p["differential"] = [{"target": "r1", "reference": "r2", "status": "shown", "displacement_px": [d, 0.0], "scale_ratio": 1.0}]
        pairs.append(p)
    return {"pairs_total": len(pairs), "pairs_listed": len(pairs), "pairs": pairs}


class Rm03Scoring(unittest.TestCase):
    """The RM-03 evaluator scores the truth, so that a missing row can never help a tracker."""

    def score(self, rep, truth):
        return rm03_score.score(rep, truth)

    def test_exact_report_scores_every_truth_row(self):
        truth = rm03_truth()
        t = self.score(rm03_report(truth), truth)
        self.assertEqual([t[k].scored() for k in rm03_score.KINDS], [24, 48, 48, 24])
        self.assertEqual(sum(t[k].failures() for k in rm03_score.KINDS), 0)
        self.assertEqual(t["regions"].json()["usable_coverage"], 1.0)

    def test_missing_duplicate_unexpected_and_truncated_rows_are_rejected(self):
        truth = rm03_truth()
        good = rm03_report(truth)
        def mutated(f):
            r = copy.deepcopy(good)
            f(r)
            return r
        cases = {
            "pair 20 deleted": lambda r: r["pairs"].pop(20),
            "pair 20 deleted, totals adjusted": lambda r: (r["pairs"].pop(20), r.update(pairs_total=23, pairs_listed=23)),
            "region row of pair 20 deleted": lambda r: r["pairs"][20]["regions"].pop(0),
            "first 5 pairs only": lambda r: r.update(pairs=r["pairs"][:5]),
            "first 5 pairs listed of 24": lambda r: r.update(pairs=r["pairs"][:5], pairs_listed=5),
            "pair repeated": lambda r: r["pairs"].__setitem__(3, copy.deepcopy(r["pairs"][2])),
            "unexpected region": lambda r: r["pairs"][4]["regions"].append(dict(r["pairs"][4]["regions"][0], id="zz")),
            "region repeated": lambda r: r["pairs"][4]["regions"].append(copy.deepcopy(r["pairs"][4]["regions"][0])),
            "residual missing": lambda r: r["pairs"][6]["regions"][0].pop("residual"),
            "differential missing": lambda r: r["pairs"][7].pop("differential"),
            "differential repeated": lambda r: r["pairs"][7]["differential"].append(copy.deepcopy(r["pairs"][7]["differential"][0])),
            "no global row": lambda r: r["pairs"][8].pop("global"),
            "measured without a displacement": lambda r: r["pairs"][9]["regions"][0].pop("displacement_px"),
            "shown with neither quantity": lambda r: r["pairs"][9]["differential"][0].update(displacement_px=None, scale_ratio=None),
            "residual of an unmeasured region": lambda r: r["pairs"][10]["regions"][0].update(status="unknown"),
            "wrong next": lambda r: r["pairs"][11].update(next=99),
            "empty": lambda r: r.update(pairs=[], pairs_total=0, pairs_listed=0),
        }
        for name, f in cases.items():
            with self.subTest(name), self.assertRaises(rm03_score.ScoreError):
                self.score(mutated(f), truth)
        with self.assertRaises(rm03_score.ScoreError):
            self.score(good, dict(truth, pairs=[]))
        bad = copy.deepcopy(truth)
        bad["pairs"][0]["expect"]["global"] = "maybe"
        with self.assertRaises(rm03_score.ScoreError):
            self.score(good, bad)

    def test_honest_abstentions_keep_the_denominators(self):
        truth = rm03_truth()
        r = rm03_report(truth)
        p = r["pairs"][20]
        p["regions"][0].update(status="unknown", reasons=["no_correspondence"], displacement_px=None, scale=None)
        p["regions"][0]["residual"] = {"status": "unknown", "why": ["region unknown"]}
        p["differential"][0] = {"target": "r1", "reference": "r2", "status": "not_justified", "why": ["target not measured"]}
        t = self.score(r, truth)
        self.assertEqual([t[k].scored() for k in rm03_score.KINDS], [24, 48, 48, 24])
        for k in ["regions", "residual", "differential"]:
            self.assertEqual(t[k].outcomes["abstained"], 1, k)
        self.assertLess(t["regions"].json()["usable_coverage"], 1.0)
        self.assertLess(t["residual"].json()["usable_coverage"], 1.0)

    def test_a_wrong_estimate_is_a_failure_with_its_confidence_kept(self):
        truth = rm03_truth()
        r = rm03_report(truth)
        r["pairs"][20]["regions"][0]["displacement_px"] = [3.0, 0.0]
        t = self.score(r, truth)
        j = t["regions"].json()
        self.assertEqual((j["outcomes"]["inaccurate"], j["displacement"]["failures"]), (1, 1))
        self.assertEqual(j["confidence"]["inaccurate"]["n"], 1)
        # Measured where abstention was required is counted apart.
        truth2 = copy.deepcopy(truth)
        truth2["pairs"][3]["expect"]["r1"] = "abstain"
        j = self.score(rm03_report(truth2), truth2)["regions"].json()
        self.assertEqual((j["outcomes"]["measured_when_abstain"], j["outcomes"]["inaccurate"]), (1, 0))

    def test_an_unknown_scale_cannot_pass(self):
        truth = rm03_truth(ref=False)
        for p in truth["pairs"]:
            p["objects"]["a"]["s"] = 1.02
            p["objects"]["a"]["t"] = [2.0 - 0.02 * 20, -0.02 * 20]
        r = rm03_report(truth)
        for p in r["pairs"]:
            p["regions"][0]["scale"] = None
        j = self.score(r, truth)["regions"].json()
        self.assertEqual((j["scale"]["unknown"], j["scale"]["correct"], j["scale"]["coverage"]), (24, 0, 0.0))
        self.assertEqual((j["outcomes"]["incomplete"], j["failures"], j["usable_coverage"]), (24, 24, 0.0))
        self.assertEqual(j["displacement"]["coverage"], 1.0)
        for p in r["pairs"]:
            p["regions"][0]["scale"] = 1.0
        w = self.score(r, truth)["regions"].json()
        self.assertEqual((w["scale"]["wrong"], w["outcomes"]["inaccurate"]), (24, 24))
        # Leaving the scale out instead of giving a wrong one changes neither the failures nor
        # the coverage that the selection rule reads.
        self.assertEqual((j["failures"], j["usable_coverage"]), (w["failures"], w["usable_coverage"]))

    def test_shared_controls(self):
        """bench/motion/rm03/scoring-controls.json: the counts the Rust scorer must give too."""
        doc = rm03_controls()
        for c in doc["controls"]:
            with self.subTest(c["name"]):
                truth, rep = rm03_control_inputs(doc, c)
                t = self.score(rep, truth)
                for k in rm03_score.KINDS:
                    want = {o: c["expect"].get(k, {}).get(o, 0) for o in rm03_score.OUTCOMES}
                    self.assertEqual(t[k].outcomes, want, k)
                for key, want in c["quantities"].items():
                    k, n = key.split(".")
                    got = {s: t[k].q[n][s] for s in rm03_score.STATES}
                    self.assertEqual(got, {s: want.get(s, 0) for s in rm03_score.STATES}, key)

    def test_command_prints_the_summary(self):
        doc = rm03_controls()
        truth, rep = rm03_control_inputs(doc, doc["controls"][1])
        with tempfile.TemporaryDirectory() as d:
            paths = [os.path.join(d, x) for x in ("t.json", "r.json")]
            for path, v in zip(paths, (truth, rep)):
                with open(path, "w") as f:
                    json.dump(v, f)
            r = subprocess.run([sys.executable, os.path.join(HERE, "rm03_score.py"), "--truth", paths[0], "--report", paths[1]], capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stderr)
            out = json.loads(r.stdout)
            self.assertEqual(out["regions"]["outcomes"]["incomplete"], 1)
            self.assertEqual(out["regions"]["quantities"]["scale"]["unknown"], 1)
            rep["pairs"].pop()
            with open(paths[1], "w") as f:
                json.dump(rep, f)
            r = subprocess.run([sys.executable, os.path.join(HERE, "rm03_score.py"), "--truth", paths[0], "--report", paths[1]], capture_output=True, text=True)
            self.assertEqual(r.returncode, 1)
            self.assertIn("error", json.loads(r.stdout))

    def test_decision_inputs_cover_all_four_kinds(self):
        truth = rm03_truth()
        r = rm03_report(truth)
        r["pairs"][3]["regions"][0]["residual"]["displacement_px"] = [9.0, 0.0]
        t = self.score(r, truth)
        d = rm03_score.decision_inputs(t)
        self.assertEqual((d["scored"], d["measurable"], d["failures"]), (24 + 48 + 48 + 24, 24 + 48 + 48 + 24, 1))
        self.assertEqual(d["correct_measurable"], 24 + 48 + 47 + 24)

    def test_rule_needs_equal_denominators(self):
        s = {"a": {"scored": 10, "failures": 0, "usable_coverage": 1.0, "median_cpu_ms_per_pair": 2},
             "b": {"scored": 9, "failures": 0, "usable_coverage": 1.0, "median_cpu_ms_per_pair": 1}}
        with self.assertRaises(rm03_score.ScoreError):
            rm03_score.rule(s, "a", "b")
        s["b"]["scored"] = 10
        self.assertEqual(rm03_score.rule(s, "a", "b"), ("b", "less CPU per pair"))
        s["a"]["failures"] = 1
        self.assertEqual(rm03_score.rule(s, "a", "b")[0], "b")


class Rm04Scoring(unittest.TestCase):
    """The RM-04 matching rules on hand-made reports: each control must change the count it
    names and nothing else (bench/motion/rm04/README.md, "Matching rules")."""

    def truth(self):
        pf = [{"pos": k, "regions": {"r1": {"box": [100 + 3 * k, 70, 40, 40], "visible": 0.0 if k == 24 else 1.0, "drawn": k != 24}}} for k in range(48)]
        return {"case": "gap", "category": "positive", "media_ms": [round(1000 * k / 30) for k in range(48)], "per_frame": pf,
                "events": [{"class": "transient_gap", "scope": "region", "region": "r1", "first": 24, "end": 25, "box": [172, 70, 40, 40]},
                           {"class": "flash", "scope": "global", "region": None, "first": 10, "end": 11, "direction": "darker", "box": [0, 0, 320, 180]}],
                "releases": [], "claims": []}

    def report(self, events, pieces=None, obs=None):
        pieces = pieces if pieces is not None else [{"piece": 1, "from": 0, "to": 23, "start": {"reason": "given"}}, {"piece": 2, "from": 25, "to": 47, "start": {"reason": "reacquired"}}]
        obs = obs or []
        return {"command": "motion track", "measured": True, "events": events, "events_total": len(events), "events_listed": len(events),
                "tracks": {"r1": {"pieces": pieces, "observations": obs, "observations_total": len(obs), "observations_listed": len(obs)}}}

    def gap(self, first=24, region="r1", box=(172, 70, 40, 40), status="candidate"):
        return {"class": "transient_gap", "status": status, "scope": "region", "region": region, "frames": [first, first + 1], "box": list(box)}

    def flash(self, scope="global", region=None, direction="darker"):
        return {"class": "flash", "status": "candidate", "scope": scope, "region": region, "frames": [10, 11], "box": [0, 0, 320, 180], "direction": direction}

    def test_exact_report_scores_clean(self):
        s = rm04_score.score(self.report([self.gap(), self.flash()]), self.truth())
        self.assertEqual(s["classes"]["transient_gap"]["detected"], 1)
        self.assertEqual(s["classes"]["flash"]["detected"], 1)
        self.assertEqual(s["false_positives"], [])
        self.assertEqual(s["failures"], [])

    def test_missing_duplicate_wrong_time_and_region(self):
        s = rm04_score.score(self.report([self.flash()]), self.truth())
        self.assertEqual(s["classes"]["transient_gap"]["missed"], 1)
        s = rm04_score.score(self.report([self.gap(), self.gap(), self.flash()]), self.truth())
        self.assertEqual((s["classes"]["transient_gap"]["detected"], s["classes"]["transient_gap"]["duplicate"]), (1, 1))
        self.assertEqual(len(s["false_positives"]), 1)
        s = rm04_score.score(self.report([self.gap(first=27), self.flash()]), self.truth())
        self.assertEqual((s["classes"]["transient_gap"]["missed"], s["classes"]["transient_gap"]["false_positive"]), (1, 1))
        s = rm04_score.score(self.report([self.gap(box=(10, 10, 40, 40)), self.flash()]), self.truth())
        self.assertEqual(s["classes"]["transient_gap"]["missed"], 1)
        s = rm04_score.score(self.report([self.gap(region="r2"), self.flash()]), self.truth())
        self.assertEqual(s["classes"]["transient_gap"]["missed"], 1)
        s = rm04_score.score(self.report([self.gap(first=25), self.flash()]), self.truth())
        self.assertEqual(s["localization"][0]["frame_error"], 1)

    def test_abstention_and_false_alarm(self):
        s = rm04_score.score(self.report([self.gap(status="undetermined"), self.flash()]), self.truth())
        self.assertEqual(s["classes"]["transient_gap"]["abstained"], 1)
        s = rm04_score.score(self.report([self.gap(), self.flash(), {**self.gap(first=40), "class": "position_jump"}]), self.truth())
        self.assertEqual(s["classes"]["position_jump"]["false_positive"], 1)

    def test_global_event_blamed_on_a_region_is_unearned(self):
        s = rm04_score.score(self.report([self.gap(), self.flash(scope="region", region="r1")]), self.truth())
        self.assertEqual(s["classes"]["flash"]["missed"], 1)
        self.assertIn("unearned_attribution", [f["kind"] for f in s["failures"]])
        s = rm04_score.score(self.report([self.gap(), self.flash(direction="brighter")]), self.truth())
        self.assertEqual(s["classes"]["flash"]["missed"], 1)

    def test_continuity_and_fabrication(self):
        s = rm04_score.score(self.report([self.gap(), self.flash()], pieces=[{"piece": 1, "from": 0, "to": 47, "start": {"reason": "given"}}]), self.truth())
        self.assertEqual([f["kind"] for f in s["failures"]], ["continuity_across_blind"])
        s = rm04_score.score(self.report([self.gap(), self.flash()], obs=[{"pos": 24, "state": "visible"}]), self.truth())
        self.assertEqual([f["kind"] for f in s["failures"]], ["fabricated_observation"])

    def test_association(self):
        t = self.truth()
        t["events"][0]["association"] = {"expect": "none"}
        g = self.gap()
        g["association"] = {"status": "run", "run": "a#1"}
        s = rm04_score.score(self.report([g, self.flash()]), t)
        self.assertEqual(s["associations"]["unearned"], 1)
        g["association"] = {"status": "unknown"}
        self.assertEqual(rm04_score.score(self.report([g, self.flash()]), t)["associations"]["correct"], 1)
        t["events"][0]["association"] = {"expect": "run", "required": ["b#2"], "allowed": ["b#2", "a#1"]}
        g["association"] = {"status": "ambiguous", "candidates": ["a#1", "b#2"]}
        self.assertEqual(rm04_score.score(self.report([g, self.flash()]), t)["associations"]["ambiguous_ok"], 1)
        g["association"] = {"status": "run", "run": "a#1"}
        self.assertEqual(rm04_score.score(self.report([g, self.flash()]), t)["associations"]["unearned"], 1)

    def test_partial_listings_are_refused(self):
        r = self.report([self.gap()])
        r["events_total"] = 5
        with self.assertRaises(rm04_score.ScoreError):
            rm04_score.score(r, self.truth())


class Rm03Criteria(unittest.TestCase):
    """scripts/rm03_criteria.py checks the frozen seed-4 criteria literally: mutations that break
    one criterion make it fail (exit status 1), and nothing is forgiven."""

    NAMES = ["y-panel55", "y-panel66-grow24", "y-panel55-grow20", "y-grow20", "y-grow20-rotate", "y-pulse22",
             "y-pan-smallfg", "y-scroll-header", "y-zoom", "y-slow-pan"]

    def make(self, d, mutate_truth=None, mutate_report=None, names=None):
        """A seed-4-like evaluation of still 30 px targets measured exactly, as WORK/set and
        WORK/reports."""
        os.makedirs(os.path.join(d, "set", "labels"))
        os.makedirs(os.path.join(d, "reports"))
        cases = []
        for name in names or self.NAMES:
            truth = rm03_truth(n=30, ref=False)
            truth["case"] = name
            for p in truth["pairs"]:
                p["objects"]["a"]["t"] = [0.0, 0.0]
            if mutate_truth:
                mutate_truth(name, truth)
            with open(os.path.join(d, "set", "labels", name + ".json"), "w") as f:
                json.dump(truth, f)
            cases.append({"case": name, "labels": f"labels/{name}.json", "cli": ["--target", "r1"]})
            for m in ("flow", "block"):
                rep = rm03_report(truth, d=0.0)
                for p in rep["pairs"]:
                    p["regions"][0]["scale_status"] = "fitted"
                if mutate_report:
                    mutate_report(name, m, rep)
                with open(os.path.join(d, "reports", f"{name}.{m}.json"), "w") as f:
                    json.dump(rep, f)
        with open(os.path.join(d, "set", "labels", "index.json"), "w") as f:
            json.dump({"cases": cases}, f)

    def run_check(self, mutate_truth=None, mutate_report=None, names=None, seed3=None):
        import rm03_criteria
        import contextlib, io
        with tempfile.TemporaryDirectory() as d:
            w4 = os.path.join(d, "w4")
            self.make(w4, mutate_truth, mutate_report, names)
            argv = ["--seed4", w4, "--json", os.path.join(d, "out.json")]
            if seed3:
                w3 = os.path.join(d, "w3")
                self.make(w3, None, seed3, ["x-a"])
                argv += ["--seed3", w3]
            out = io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
                code = rm03_criteria.main(argv)
            res = None
            if os.path.exists(os.path.join(d, "out.json")):
                with open(os.path.join(d, "out.json")) as f:
                    res = json.load(f)
            return code, res, out.getvalue()

    def unmet(self, res):
        return sorted(f"{m} {k}" for m, v in res.items() for k, c in v.items() if not c["met"])

    def test_exact_reports_meet_every_criterion(self):
        code, res, out = self.run_check(seed3=lambda name, m, rep: None)
        self.assertEqual((code, self.unmet(res)), (0, []), out)
        self.assertIn("UNMET: none", out)

    def test_each_criterion_fails_on_its_mutation(self):
        def abstain_global(name, truth):
            if name == "y-panel55":
                truth["pairs"][4]["expect"]["global"] = "abstain"
        def residual(name, m, rep):
            if name == "y-panel55":
                rep["pairs"][7]["regions"][0]["residual"]["displacement_px"] = [0.3, 0.0]
        def rotate_abstain(name, truth):
            if name == "y-grow20-rotate":
                truth["pairs"][2]["expect"]["r1"] = "abstain"
        def pulse_wrong(name, m, rep):
            if name == "y-pulse22" and m == "block":
                rep["pairs"][9]["regions"][0]["scale"] = 1.05
        def pulse_small(name, truth):
            if name == "y-pulse22":
                truth["frames"][9]["objects"]["a"]["box"] = [10, 10, 22, 22]
        def zoom_wrong(name, m, rep):
            if name == "y-zoom" and m == "flow":
                rep["pairs"][3]["global"]["translation_px"] = [2.0, 0.0]
        cases = {
            "1": ({"flow 1", "block 1"}, abstain_global, None),
            "2": ({"flow 2", "block 2"}, None, residual),
            "4 rotation": ({"flow 4", "block 4"}, rotate_abstain, None),
            "4 wrong pulse scale": ({"block 4"}, None, pulse_wrong),
            "4 scale where not applicable": ({"flow 4", "block 4"}, pulse_small, None),
            "5": ({"flow 5"}, None, zoom_wrong),
        }
        for label, (want, mt, mr) in cases.items():
            with self.subTest(label):
                code, res, out = self.run_check(mt, mr)
                self.assertEqual((code, set(self.unmet(res))), (1, want), out)

    def test_criterion_3_counts_fitted_and_right_scales_against_90_percent(self):
        def wrong(k):
            def f(name, m, rep):
                if name == "y-panel66-grow24":
                    for p in rep["pairs"][:k]:
                        p["regions"][0]["scale"] = 1.02
            return f
        def unit(name, m, rep):
            if name == "y-panel66-grow24":
                for p in rep["pairs"][:3]:
                    p["regions"][0]["scale_status"] = "unit_supported"
        code, res, out = self.run_check(mutate_report=wrong(2))
        self.assertEqual((code, res["flow"]["3"]["grow24_fitted_within_0_01"], res["flow"]["3"]["grow24_needed"]), (0, 27, 27), out)
        code, res, out = self.run_check(mutate_report=wrong(3))
        self.assertEqual((code, self.unmet(res)), (1, ["block 3", "flow 3"]), out)
        # A right scale that is not fitted does not count (here also not wrong).
        code, res, out = self.run_check(mutate_report=unit)
        self.assertEqual((code, res["block"]["3"]["grow24_fitted"]), (1, 26), out)

    def test_seed3_bounds_and_bad_input(self):
        def block_scales(k):
            def f(name, m, rep):
                if m == "block":
                    for p in rep["pairs"][:k]:
                        p["regions"][0]["scale"] = 1.012
            return f
        code, res, out = self.run_check(seed3=block_scales(5))
        self.assertEqual((code, res["block"]["6"]["region_scales_outside_0_01"]), (0, 5), out)
        code, res, out = self.run_check(seed3=block_scales(6))
        self.assertEqual((code, self.unmet(res)), (1, ["block 6"]), out)
        code, res, out = self.run_check(seed3=lambda name, m, rep: m == "flow" and rep["pairs"][0]["regions"][0].update(displacement_px=[3.0, 0.0]))
        self.assertEqual((code, self.unmet(res)), (1, ["flow 6"]), out)
        # A missing case: bad input, no verdict.
        code, res, out = self.run_check(names=[n for n in self.NAMES if n != "y-zoom"])
        self.assertEqual((code, res), (2, None), out)


class Rm05Eval(unittest.TestCase):
    """scripts/motion_rm05_eval.py counts images and bytes on disk itself and flags a report that
    disagrees with the disk or exceeds its budget."""

    def report(self, images, nbytes, max_images=3, max_bytes=1000):
        return {"index": {"status": "fresh"}, "budget": {"max_images": max_images, "max_bytes": max_bytes, "images": images, "bytes": nbytes},
                "moments": [{"kind": "window", "key": {}, "status": "placed", "coverage": {"frames": 10, "frames_shown": 2, "alerts": {"shown": 1, "total": 2},
                                                                                        "transitions": {"shown": 1, "total": 1, "without_alerts": 0, "without_alerts_shown": 0}}}],
                "cost": {"decoded_samples": 7, "frames_total": 100, "detector_s": 0.0}, "omitted_total": 4, "next_window": {"frames": [3, 5]}, "tokens": {"measured": False}}

    def test_disk_is_counted_apart_from_the_report(self):
        with tempfile.TemporaryDirectory() as d:
            self.assertEqual(motion_rm05_eval.on_disk(d), (0, 0))
            os.makedirs(os.path.join(d, "images"))
            for name, size in (("a.png", 300), ("b.png", 200)):
                with open(os.path.join(d, "images", name), "wb") as f:
                    f.write(b"x" * size)
            disk = motion_rm05_eval.on_disk(d)
            self.assertEqual(disk, (2, 500))
            row = motion_rm05_eval.summarize(self.report(2, 500), disk)
            self.assertTrue(row["within_budget"] and row["report_matches_disk"])
            self.assertEqual(row["moments"][0]["frames_shown"], "2/10")
            self.assertEqual(row["moments"][0]["alerts_shown"], "1/2")
            self.assertFalse(motion_rm05_eval.summarize(self.report(2, 400), disk)["report_matches_disk"])
            self.assertFalse(motion_rm05_eval.summarize(self.report(2, 500, max_bytes=499), disk)["within_budget"])
            self.assertFalse(motion_rm05_eval.summarize(self.report(2, 500, max_images=1), disk)["within_budget"])

    def test_a_used_work_directory_is_refused(self):
        with tempfile.TemporaryDirectory() as d:
            open(os.path.join(d, "keep"), "w").close()
            r = subprocess.run([sys.executable, os.path.join(HERE, "motion_rm05_eval.py"), "--retina", "/nonexistent", "--work", d], capture_output=True, text=True)
            self.assertEqual(r.returncode, 2, r.stderr)
            self.assertEqual(os.listdir(d), ["keep"])


class Rm06Consumer(unittest.TestCase):
    """scripts/motion_consumer.py reads only the documented CLI and JSON. A stand-in binary that
    prints canned documents exercises what the real binary cannot be made to do on demand."""

    def fake(self, d, contract_version=1, compare=None, code=0):
        contract = {"schema": "retina-motion-contract/1", "contract": {"version": contract_version}, "future_field": [1]}
        path = os.path.join(d, "fake-retina")
        with open(path, "w") as f:
            f.write("#!%s\nimport json, sys\nsub = sys.argv[2]\n" % sys.executable)
            f.write("docs = %r\n" % ({"contract": contract, "compare": compare},))
            f.write("print(json.dumps(docs[sub]))\nsys.exit(%d if sub == 'compare' else 0)\n" % code)
        os.chmod(path, 0o755)
        return path

    def report(self, outcome, status, schema="retina-motion-compare/1", items=None, warnings=None, pair_outcome=None):
        its = [{"id": "u.%d" % k, "class": "position_jump", "region": "card", "outcome": o, "reasons": []} for k, o in enumerate(items or [])]
        return {"schema": schema, "outcome": outcome, "exit_status": status, "unknown_new_field": {"x": 1}, "differences": [], "warnings": warnings or [],
                "pairs": [{"unit": "marker:a#1", "outcome": pair_outcome or outcome, "reasons": [], "items": its}]}

    def verify(self, d, doc, code):
        binary = self.fake(d, compare=doc, code=code)
        ns = motion_consumer.argparse.Namespace(retina=binary, before="b", after="a", out=None)
        return motion_consumer.cmd_verify(ns)

    def test_exit_mapping_and_unknown_fields(self):
        import contextlib, io
        with tempfile.TemporaryDirectory() as d, contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(self.verify(d, self.report("fixed", 0, items=["fixed"]), 0), 0)
            self.assertEqual(self.verify(d, self.report("unchanged", 0), 0), 0)  # clean on both sides
            self.assertEqual(self.verify(d, self.report("regression", 10, items=["new_regression"]), 10), 20)
            self.assertEqual(self.verify(d, self.report("insufficient_evidence", 11), 11), 21)
            self.assertEqual(self.verify(d, self.report("incomparable", 12), 12), 21)

    def test_only_a_real_correction_is_verified(self):
        import contextlib, io
        warn = lambda effect: [{"code": "units_not_compared", "effect": effect, "message": "x"}]
        with tempfile.TemporaryDirectory() as d, contextlib.redirect_stdout(io.StringIO()):
            # the defect stays: unchanged with an item
            self.assertEqual(self.verify(d, self.report("unchanged", 0, items=["unchanged"]), 0), 21)
            # a fix beside a remaining defect, the report's own outcome is `fixed`
            self.assertEqual(self.verify(d, self.report("fixed", 0, items=["fixed", "unchanged"]), 0), 21)
            # a fixed outcome that lists no fixed item is not a correction
            self.assertEqual(self.verify(d, self.report("fixed", 0), 0), 21)
            # any item still unresolved
            self.assertEqual(self.verify(d, self.report("fixed", 0, items=["fixed", "insufficient_evidence"]), 0), 21)
            # warnings withhold, and so does an effect the consumer does not know
            self.assertEqual(self.verify(d, self.report("fixed", 0, items=["fixed"], warnings=warn("withholds_success")), 0), 21)
            self.assertEqual(self.verify(d, self.report("fixed", 0, items=["fixed"], warnings=warn("something_new")), 0), 21)
            self.assertEqual(self.verify(d, self.report("fixed", 0, items=["fixed"], warnings=warn("none")), 0), 0)
            # a pair left unsettled inside a "fixed" report
            self.assertEqual(self.verify(d, self.report("fixed", 0, items=["fixed"], pair_outcome="insufficient_evidence"), 0), 21)
            # an unknown pair outcome beside a good overall result and good items
            self.assertEqual(self.verify(d, self.report("fixed", 0, items=["fixed"], pair_outcome="partially_examined"), 0), 21)
            self.assertEqual(self.verify(d, self.report("unchanged", 0, pair_outcome="partially_examined"), 0), 21)
            # an unknown overall outcome
            self.assertEqual(self.verify(d, self.report("something_new", 0, items=["fixed"]), 0), 21)
            # a regression keeps its own status even beside a warning
            self.assertEqual(self.verify(d, self.report("regression", 10, items=["new_regression"], warnings=warn("withholds_success")), 10), 20)

    def test_unknown_versions_are_refused(self):
        with tempfile.TemporaryDirectory() as d:
            ns = motion_consumer.argparse.Namespace(retina=self.fake(d, contract_version=2), before="b", after="a", out=None)
            with self.assertRaises(motion_consumer.Refused):
                motion_consumer.cmd_verify(ns)
            with self.assertRaises(motion_consumer.Refused):
                self.verify(d, self.report("fixed", 0, schema="retina-motion-compare/2", items=["fixed"]), 0)

    def test_exit_and_report_must_agree(self):
        with tempfile.TemporaryDirectory() as d:
            with self.assertRaises(RuntimeError):
                self.verify(d, self.report("fixed", 0), 10)

    def test_operational_errors_are_not_verdicts(self):
        with tempfile.TemporaryDirectory() as d:
            for code in (1, 2, 3):
                with self.assertRaises(RuntimeError):
                    self.verify(d, {"schema": "retina-motion-compare/1", "error": "boom"}, code)

    def test_evidence_must_match_its_report(self):
        with tempfile.TemporaryDirectory() as d:
            png = motion_consumer.PNG + b"\x00\x00\x00\rIHDR" + (4).to_bytes(4, "big") + (2).to_bytes(4, "big") + b"\x08\x02\x00\x00\x00"
            with open(os.path.join(d, "a.png"), "wb") as f:
                f.write(png)
            good = {"images": [{"file": "a.png", "pos": 0, "pts_s": 0.0, "size": [4, 2], "bytes": len(png)}]}
            self.assertEqual(motion_consumer.retrieve(good, d)[0]["size"], [4, 2])
            for bad in ({"file": "a.png", "pos": 0, "pts_s": 0.0, "size": [5, 2], "bytes": len(png)},
                        {"file": "a.png", "pos": 0, "pts_s": 0.0, "size": [4, 2], "bytes": len(png) + 1},
                        {"file": "missing.png", "pos": 0, "pts_s": 0.0, "size": [4, 2], "bytes": 1}):
                with self.assertRaises((RuntimeError, OSError)):
                    motion_consumer.retrieve({"images": [bad]}, d)
            with open(os.path.join(d, "t.png"), "wb") as f:
                f.write(b"not a png at all, twenty-four bytes")
            with self.assertRaises(RuntimeError):
                motion_consumer.retrieve({"images": [{"file": "t.png", "pos": 0, "pts_s": 0.0, "size": [1, 1], "bytes": 1}]}, d)


if __name__ == "__main__":
    unittest.main()
