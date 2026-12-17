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


if __name__ == "__main__":
    unittest.main()
