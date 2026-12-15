#!/usr/bin/env python3
"""Controls for the conformance harness: it must not be able to hide a difference. The tools
are doubles in memory (no FFmpeg, no Retina), so `python3 tests/compat/test_compat.py` runs
anywhere; CI runs it in the lint job."""
import contextlib, io, os, shutil, sys, tempfile, time, unittest
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import compat


class Doubles(unittest.TestCase):
    """run_case with `run_arm` replaced: each call takes the next scripted result of its tool.
    A result is (seconds, stdout) or (seconds, {file: text}), with an optional exit code."""

    def run_case(self, ffmpeg, retina, keep=True, **case):
        self.dirs = {"ffmpeg": [], "retina": []}
        left = {"ffmpeg": list(ffmpeg), "retina": list(retina)}
        with tempfile.TemporaryDirectory() as tmp:
            clip = os.path.join(tmp, "clip.webm")
            open(clip, "w").close()

            def run_arm(argv, cwd, cpus):
                tool = "ffmpeg" if argv[0] == "ffmpeg" else "retina"
                wall, out, *rc = left[tool].pop(0)
                self.dirs[tool].append(cwd)
                if isinstance(out, dict):
                    for name, text in out.items():
                        self.assertFalse(os.path.exists(os.path.join(cwd, name)), "a run wrote over another run's file")
                        with open(os.path.join(cwd, name), "w") as f:
                            f.write(text)
                    out = ""
                rc, err, late = (*rc, 0, "", False)[:3] if not rc else (rc[0], (rc[1:] or [""])[0], rc[0] == "late")
                return dict(rc=124 if late else rc, stdout=out, stderr=err, wall=wall, limit="the time limit (900 s)" if late else None)

            c = dict(id="t", cmd="ffmpeg -i {in} out.txt", clip="c", check=["stdout"])
            c.update(case)
            with mock.patch.object(compat, "run_arm", run_arm), mock.patch.object(compat, "WORK", os.path.join(tmp, "work")):
                r = compat.run_case(c, {"c": clip}, "/bin/retina", None, keep)
                # The files of every run are still there, next to their own numbers.
                self.files = {t: [sorted(os.listdir(d)) if os.path.isdir(d) else None for d in ds] for t, ds in self.dirs.items()}
        self.assertEqual(len(set(self.dirs["ffmpeg"] + self.dirs["retina"])), len(self.dirs["ffmpeg"]) + len(self.dirs["retina"]))
        return r

    # ---- the oracle waiver

    def test_unstable_oracle_that_never_gave_retinas_result_is_a_mismatch(self):
        r = self.run_case([(1, "10"), (1, "11"), (1, "12"), (1, "13")], [(1, "90"), (1, "90")], repeat=False)
        self.assertEqual((r["status"], r["oracle_matches"], r["oracle_runs"]), ("MISMATCH", 0, 4))

    def test_unstable_oracle_that_gave_retinas_result_once_is_waived(self):
        r = self.run_case([(1, "10"), (1, "11"), (1, "12"), (1, "90")], [(1, "90"), (1, "90")], repeat=False)
        self.assertEqual((r["status"], r["oracle_matches"]), ("ORACLE_UNSTABLE", 1))

    def test_stable_oracle_is_never_waived(self):
        r = self.run_case([(1, "10")] * 4, [(1, "90")] * 2, repeat=False)
        self.assertEqual(r["status"], "MISMATCH")

    def test_retina_that_changes_is_never_waived(self):
        r = self.run_case([(1, "10"), (1, "11"), (1, "10"), (1, "11")], [(1, "90"), (1, "10")], repeat=False)
        self.assertEqual(r["status"], "MISMATCH")
        r = self.run_case([(1, "10"), (1, "11"), (1, "10"), (1, "11")], [(1, "10"), (1, "11")])
        self.assertEqual(r["status"], "MISMATCH")

    def test_truth_table_of_the_waiver(self):
        self.assertTrue(compat.waived([[False, False], [True, True]], False, True))
        self.assertFalse(compat.waived([[True, False], [False, True]], False, True))
        self.assertFalse(compat.waived([[True, True]], True, True))
        self.assertFalse(compat.waived([[True, True]], False, False))
        self.assertFalse(compat.waived([], False, True))

    # ---- one directory per run

    def test_the_faster_run_does_not_lend_its_time_to_the_other_runs_files(self):
        # Retina's fast first run wrote 90, its slow second one 10: PASS "identical" before.
        case = dict(check=["files"], cmd="ffmpeg -i {in} out.txt")
        r = self.run_case([(0.1, {"out.txt": "10"}), (1.1, {"out.txt": "10"}), (1, {"out.txt": "10"}), (1, {"out.txt": "10"})],
                          [(0.1, {"out.txt": "90"}), (1.1, {"out.txt": "10"})], **case)
        self.assertEqual(r["status"], "MISMATCH")
        self.assertIn("Retina's disagree", r["detail"])
        self.assertEqual(self.files["retina"], [["in.webm", "in2.webm", "out.txt"]] * 2)

    def test_a_repeat_that_fails_is_seen(self):
        r = self.run_case([(0.1, "1"), (0.1, "1")], [(0.1, "1"), (0.1, "", 1)])
        self.assertEqual(r["status"], "ERROR")

    def test_the_faster_wall_time_is_reported_when_the_runs_agree(self):
        r = self.run_case([(0.4, "1"), (0.3, "1")], [(0.2, "1"), (0.1, "1")])
        self.assertEqual((r["status"], r["wall_ffmpeg"], r["wall_retina"]), ("PASS", 0.3, 0.1))

    # ---- a pass compares something

    def test_nothing_compared_is_not_a_pass(self):
        r = self.run_case([(1, "")], [(1, "")], repeat=False)
        self.assertEqual(r["status"], "HARNESS_ERROR")
        r = self.run_case([(1, "")], [(1, "")], repeat=False, check=["log:scdet"])
        self.assertEqual(r["status"], "HARNESS_ERROR")
        r = self.run_case([(1, {})], [(1, {})], repeat=False, check=["files"])
        self.assertEqual(r["status"], "HARNESS_ERROR")
        r = self.run_case([(1, "")], [(1, "")], repeat=False, empty_ok="both print nothing")
        self.assertEqual(r["status"], "PASS")

    def test_a_row_names_what_it_compares(self):
        for check in ([], ["stdotu"], ["exit", "files"]):
            self.assertEqual(self.run_case([], [], check=check)["status"], "HARNESS_ERROR")

    # ---- documented differences have a limit

    def test_deviation_limits(self):
        dev = dict(repeat=False, deviation="documented")
        far = ([(1, "volume 10")] * 4, [(1, "volume 12")] * 2)
        self.assertEqual(self.run_case(*far, **dev)["status"], "HARNESS_ERROR")
        self.assertEqual(self.run_case(*far, **dev, deviation_limit={"abs": 1})["status"], "MISMATCH")
        self.assertEqual(self.run_case(*far, **dev, deviation_limit={"abs": 2})["status"], "DEVIATION")
        # A text of the report is not a limit: it says nothing of what was not compared.
        self.assertEqual(self.run_case(*far, **dev, deviation_limit={"detail": "volume"})["status"], "HARNESS_ERROR")

    def test_deviation_reports_pair_outside_the_bound(self):
        r = self.run_case([(1, "volume 10")] * 4, [(1, "volume 11"), (1, "volume 13")],
                          deviation="documented", deviation_limit={"abs": 2})
        self.assertEqual(r["status"], "MISMATCH")
        self.assertIn("FFmpeg run 1 vs Retina run 2", r["detail"])

    def test_repeat_video_requires_identical_decodes_even_on_slow_runs(self):
        streams = dict(streams=[dict(codec_type="video", width=2, height=2)])
        with mock.patch.object(compat, "probe_json", return_value=streams), \
                mock.patch.object(compat, "frames_of", side_effect=[[b"a"], [b"a"], [b"a"], [b"b"]]):
            r = self.run_case([(3, "ok")] * 2, [(3, "ok")] * 2, repeat_video="out.webm")
        self.assertEqual(r["status"], "MISMATCH")
        self.assertIn("retina runs 1 and 2", r["detail"])

    def test_levels_over_frames_of_other_lengths(self):
        def text(step, level, n=40):
            return "".join(f"frame:{i}    pts:{i}   pts_time:{i * step:.6f}\nlavfi.rms={level}\n" for i in range(int(n * 0.05 / step)))
        dev = dict(repeat=False, deviation="documented", deviation_limit={"series_db": 0.5})
        a = [(1, text(0.05, -20))] * 4
        self.assertEqual(self.run_case(a, [(1, text(0.0125, -20.2))] * 2, **dev)["status"], "DEVIATION")
        self.assertEqual(self.run_case(a, [(1, text(0.0125, -23))] * 2, **dev)["status"], "MISMATCH")
        self.assertEqual(self.run_case(a, [(1, text(0.0125, -20, 20))] * 2, **dev)["status"], "MISMATCH")
        self.assertEqual(self.run_case(a, [(1, "nothing\nhere")] * 2, **dev)["status"], "MISMATCH")

    # ---- failures

    FAIL = dict(repeat=False, expect_fail=dict(ffmpeg=[234], retina=[1], says="bad format"), check=["exit"])

    def test_an_expected_failure_is_that_failure(self):
        run = lambda f, r: self.run_case([(1, "", *f)], [(1, "", *r)], **self.FAIL)["status"]
        self.assertEqual(run((234,), (1, "bad format x")), "PASS")
        self.assertEqual(run((234,), (0, "bad format x")), "ERROR")
        self.assertEqual(run((234,), (2, "bad format x")), "ERROR")
        self.assertEqual(run((234,), (1, "another reason")), "ERROR")
        self.assertEqual(run((1,), (1, "bad format x")), "ORACLE_FAIL")
        self.assertEqual(self.run_case([], [], repeat=False, expect_fail=True)["status"], "HARNESS_ERROR")

    def test_a_crash_or_a_timeout_is_never_an_expected_failure(self):
        for end in ((101, "thread panicked at x: bad format"), (1, "bad format; thread 'main' panicked at x"), (124,), (-9, "bad format"), (-11,), (139,), ("late", "bad format")):
            r = self.run_case([(1, "", 234)], [(1, "", *end)], **self.FAIL)
            self.assertEqual(r["status"], "ERROR", (end, r["detail"]))
        for end in ((-9,), (137,), ("late",)):
            r = self.run_case([(1, "", *end)], [(1, "", 1, "bad format")], **self.FAIL)
            self.assertEqual(r["status"], "ORACLE_FAIL", end)
        # Nor is it a difference in an ordinary row.
        self.assertEqual(self.run_case([(1, "1")], [(1, "1", -6)], repeat=False)["status"], "ERROR")

    def test_a_documented_refusal(self):
        row = dict(repeat=False, check=["files"], refuses="subtitle")
        self.assertEqual(self.run_case([(1, {"o.txt": "1"})], [(1, "", 69, "unsupported: subtitle tracks")], **row)["status"], "REFUSED")
        self.assertEqual(self.run_case([(1, {"o.txt": "1"})], [(1, "", 69, "unsupported: filter x")], **row)["status"], "ERROR")
        self.assertEqual(self.run_case([(1, {"o.txt": "1"})], [(1, {"o.txt": ""}, 69, "subtitle")], **row)["status"], "ERROR")
        self.assertEqual(self.run_case([(1, {"o.txt": "1"})], [(1, {"o.txt": "1"})], **row)["status"], "ERROR")

    # ---- timing and output

    def test_a_slow_match_is_slow_and_a_slow_mismatch_is_both(self):
        r = self.run_case([(1, "1")], [(3, "1")], repeat=False)
        self.assertEqual((r["status"], r["timing"]), ("SLOW", "SLOW"))
        r = self.run_case([(1, "1")] * 4, [(3, "2")] * 2, repeat=False)
        self.assertEqual((r["status"], r["timing"]), ("MISMATCH", "SLOW"))


class Gate(unittest.TestCase):
    def status(self, *statuses, timing_gate=False):
        rs = [dict(id=f"r{i}", clip="c", status=s, timing="SLOW" if s == "SLOW" else None, ratio=2.0, wall_retina=2.0, wall_ffmpeg=1.0) for i, s in enumerate(statuses)]
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            rc = compat.report(rs, timing_gate)
        return rc, out.getvalue()

    def test_slow_alone_passes_the_output_gate_and_stays_listed(self):
        rc, text = self.status("PASS", "SLOW")
        self.assertEqual(rc, 0)
        self.assertIn("output: PASS", text)
        self.assertIn("timing: SLOW (1 of 2", text)
        self.assertIn("r1 @ c", text)
        self.assertEqual(self.status("PASS", "SLOW", timing_gate=True)[0], 3)
        self.assertEqual(self.status("PASS", timing_gate=True)[0], 0)

    def test_every_case_that_did_not_compare_well_fails_the_output_gate(self):
        for s in ("MISMATCH", "ERROR", "UNSUPPORTED", "ORACLE_FAIL", "HARNESS_ERROR"):
            for gate in (False, True):
                self.assertEqual(self.status("PASS", "SLOW", s, timing_gate=gate)[0], 1, s)
        self.assertEqual(self.status("PASS", "DEVIATION", "ORACLE_UNSTABLE")[0], 0)
        self.assertEqual(self.status()[0], 1)


class Inputs(unittest.TestCase):
    def preflight(self, cases, corpus):
        err = io.StringIO()
        with tempfile.TemporaryDirectory() as cache, mock.patch.object(compat, "CACHE", cache), mock.patch.object(compat, "CORPUS_DIR", corpus), \
                contextlib.redirect_stderr(err), self.assertRaises(SystemExit) as e:
            compat.preflight(cases)
        self.assertEqual(e.exception.code, 2)
        return err.getvalue()

    def test_missing_clips_stop_the_run_by_name(self):
        with tempfile.TemporaryDirectory() as empty:
            text = self.preflight([dict(id="a", clip="food24"), dict(id="b", clip="audio_f32"), dict(id="c", clip="drone1", clip2="coast_black_tail")], empty)
        for name in ("food24", "audio_f32", "drone1", "coast_black_tail", "3 of 3 cases"):
            self.assertIn(name, text)

    def test_no_case_and_unknown_clips_stop_the_run(self):
        self.assertIn("no case selected", self.preflight([], "/nowhere"))
        self.assertIn("typo24", self.preflight([dict(id="a", clip="typo24")], "/nowhere"))

    def test_the_clip_of_a_row_does_not_depend_on_what_is_on_disk(self):
        rows = compat.load_corpus()
        cases = compat.expand(rows, False)
        self.assertEqual(len(cases), len(rows))
        self.assertFalse({c["clip"] for c in cases} - set(compat.CLIP_NAMES))

    def test_every_row_of_the_corpus_is_well_formed(self):
        for r in compat.load_corpus():
            checks = r.get("check", ["files"])
            self.assertTrue(checks, r["id"])
            self.assertTrue(all(map(compat.known_check, checks)), r["id"])
            self.assertEqual("deviation" in r, "deviation_limit" in r, r["id"])
            self.assertNotIn("detail", r.get("deviation_limit", {}), r["id"])
            fail = r.get("expect_fail")
            self.assertTrue(fail is None or {"ffmpeg", "retina", "says"} == set(fail), r["id"])


class Limits(unittest.TestCase):
    """The memory and time limits, with real commands and a small limit (512 MB): the one that goes
    over it stops by itself at 1.5 GB. Nothing here depends on how fast the computer is: a command
    that is to be stopped waits a minute for it."""
    HOG = "import time\nb = [(bytearray(b'x') * (16 << 20), time.sleep(.01)) for _ in range(96)]\ntime.sleep(60)\nprint('end')"
    SLEEP = "import time; time.sleep(60)"

    def run_case(self, code, limit=512 << 20, timeout=50, **case):
        """A row whose tools both run `code` in Python."""
        real = compat.run_arm
        with tempfile.TemporaryDirectory() as tmp:
            clip = os.path.join(tmp, "clip.webm")
            open(clip, "w").close()
            arm = lambda argv, cwd, cpus: real([sys.executable, "-c", code[os.path.basename(argv[0])]], cwd, None)
            with mock.patch.object(compat, "run_arm", arm), mock.patch.object(compat, "WORK", os.path.join(tmp, "work")), \
                    mock.patch.object(compat, "MEMORY", limit), mock.patch.object(compat.guard, "TIMEOUT", timeout):
                return compat.run_case(dict(dict(id="t", cmd="ffmpeg -i {in}", clip="c", check=["stdout"], repeat=False, max_ratio=1e9), **case), {"c": clip}, "/bin/retina", None, False)

    @unittest.skipUnless(compat.guard.memory_is_watched(), "no /proc and no ps")
    def test_a_command_over_the_memory_limit_is_an_error(self):
        fine = "print('full')"
        self.assertEqual(self.run_case(dict(ffmpeg=fine, retina=fine))["status"], "PASS")
        for code, status in ((dict(ffmpeg=fine, retina=self.HOG), "ERROR"), (dict(ffmpeg=self.HOG, retina=fine), "ORACLE_FAIL"), (dict(ffmpeg=self.HOG, retina=self.HOG), "ORACLE_FAIL")):
            # Also where both tools are to fail, whatever the exit code and the text.
            for more in ({}, dict(check=["exit"], expect_fail=dict(ffmpeg=[0, -9, 137], retina=[0, -9, 137], says="")), dict(deviation="x", deviation_limit={"rel": 9})):
                r = self.run_case(code, **more)
                self.assertEqual(r["status"], status, r)
                self.assertIn("memory limit (0.50 GiB)", r["detail"])
                self.assertIn(status, compat.OUTPUT_FAILS)
        # The set-up of a row too.
        r = self.run_case(dict(ffmpeg=self.HOG, retina=fine), setup="ffmpeg x")
        self.assertEqual(r["status"], "ORACLE_FAIL")
        self.assertIn("setup ended by the memory limit", r["detail"])

    def test_a_command_over_the_time_limit_is_an_error(self):
        r = self.run_case(dict(ffmpeg="print(1)", retina=self.SLEEP), timeout=8)
        self.assertEqual((r["status"], "the time limit (8 s)" in r["detail"]), ("ERROR", True))

    def test_a_decoder_of_the_harness_that_is_stopped_is_no_result(self):
        # An output limit of the decoding: half of the frames of both files would look the same.
        with mock.patch.object(compat, "MEMORY", 64 << 20), self.assertRaisesRegex(compat.Stopped, "memory limit"):
            compat.tool([sys.executable, "-c", "import sys,time\nfor _ in range(20): sys.stdout.buffer.write(b'x' * (8 << 20)); sys.stdout.flush()\ntime.sleep(60)"])
        with self.assertRaisesRegex(compat.Stopped, "signal 9"):
            compat.tool([sys.executable, "-c", "import os; os.kill(os.getpid(), 9)"])

    def test_children_count_and_are_stopped(self):
        guard = compat.guard
        code = f"import subprocess, sys\nsubprocess.run([sys.executable, '-c', {self.HOG!r}])"
        for proc, ps in ((guard.PROC, guard.PS), (False, shutil.which("ps"))):  # /proc, then ps as on macOS
            if not proc and not ps:
                continue
            with mock.patch.object(guard, "PROC", proc), mock.patch.object(guard, "PS", ps):
                r = guard.run([sys.executable, "-c", code], memory=256 << 20)
            self.assertEqual((r.kind, r.stdout), ("memory", b""))

    def test_commands_at_the_same_time_share_the_limit(self):
        from concurrent.futures import ThreadPoolExecutor
        # Each is under 400 MB, both are over it: the larger one is stopped, the other one ends well.
        code = """import os, sys, time
b = [bytearray(b'x') * (1 << 20) for _ in range(int(sys.argv[1]))]
open(sys.argv[2], 'w').close()
while not os.path.exists(sys.argv[3]): time.sleep(.02)
print('end')"""
        with tempfile.TemporaryDirectory() as d, ThreadPoolExecutor(1) as ex:
            full, done = os.path.join(d, "full"), os.path.join(d, "done")
            run = lambda mb, *f: compat.guard.run([sys.executable, "-c", code, str(mb), *f], memory=400 << 20, timeout=100)
            small = ex.submit(run, 100, full, done)
            while not os.path.exists(full) and not small.done():
                time.sleep(.02)
            large = run(350, os.path.join(d, "x"), os.path.join(d, "never"))
            open(done, "w").close()
            small = small.result()
        self.assertEqual((small.limit, small.stdout.strip(), large.kind), (None, b"end", "memory"))

    def test_sources_without_an_end_are_found(self):
        e = compat.endless_sources
        for cmd in ("ffmpeg -f lavfi -i color=red:s=200x120 -frames:v 1 o.png", "ffmpeg -f lavfi -i testsrc o.mp4", "ffmpeg -f lavfi -i color=red -t 1 o.mp4",
                    "ffmpeg -f lavfi -i sine=440:d=-1 o.wav", "ffmpeg -f lavfi -i color=d=0 o.wav", "ffmpeg -t 1 -i a.mp4 -f lavfi -i anullsrc o.mp4",
                    'ffmpeg -i a.mp4 -filter_complex "color=red:s=8x8[b];[b][0:v]overlay=shortest=1" o.mp4', 'ffmpeg -i a -filter_complex "[0:v]null[a];anullsrc=r=48000[b]" o.mp4',
                    "ffmpeg -f lavfi -i \"testsrc=s=8x8,split[a][b];[a]palettegen[p];[b][p]paletteuse\" o.gif", "ffmpeg -f lavfi -i color@x=red o.mp4",
                    "ffmpeg -f lavfi -i \"drawtext=text='a\\:d=3',null;color=c=red\" o.mp4"):
            self.assertEqual(len(e(cmd)), 1, cmd)
        for cmd in ("ffmpeg -f lavfi -i color=red:d=0.04 -frames:v 1 o.png", "ffmpeg -f lavfi -i sine=440:duration=1 o.wav", "ffmpeg -f lavfi -t 1 -i color=red o.mp4",
                    "ffmpeg -i color.mp4 -vf drawbox=color=red o.mp4", "ffmpeg -i a -filter_complex \"anullsrc,atrim=0:5[a]\" o.wav", "ffmpeg -i a -vf \"color=c=red:d=1[x];[in][x]overlay\" o.mp4",
                    "ffmpeg -i a -filter_complex \"anullsrc=r=48000,atrim=duration=5[a]\" o.wav", "ffprobe -i x.mp4"):
            self.assertEqual(e(cmd), [], cmd)
        self.assertEqual(e("ffmpeg -i a -/filter_complex g.txt o.wav", {"g.txt": "anullsrc=r=48000[a]"}), ["anullsrc=r=48000[a]"])
        self.assertEqual(e("ffmpeg -i a -filter_complex_script g.txt o.wav", {"g.txt": "anullsrc=d=1[a]"}), [])

    def test_a_row_with_a_source_without_an_end_stops_the_run(self):
        row = '[[case]]\nid = "x"\nrow = 1\ncmd = "ffmpeg -f lavfi -i color=red -frames:v 1 o.png"\n'
        for more, stops in (("", True), ('endless_source = " "\n', True), ('endless_source = "the end is what the row tests"\n', False)):
            with tempfile.TemporaryDirectory() as tmp, mock.patch.object(compat, "HERE", tmp):
                with open(os.path.join(tmp, "corpus.toml"), "w") as f:
                    f.write(row + more)
                err = io.StringIO()
                if stops:
                    with contextlib.redirect_stderr(err), self.assertRaises(SystemExit) as end:
                        compat.load_corpus()
                    self.assertEqual(end.exception.code, 2)
                    self.assertIn("row x has a source without an end: color=red", err.getvalue())
                else:
                    self.assertEqual(len(compat.load_corpus()), 1)


class Banner(unittest.TestCase):
    TEXT = """ffprobe version 8
Input #0, mov,mp4, from 'in.mp4':
  Metadata:
    encoder         : Lavf
  Duration: 00:01:08.43, start: 0.000000, bitrate: 7998 kb/s
  Stream #0:0[0x1](eng): Video: h264 (High) (avc1 / 0x31637661), yuv420p(tv, bt709, progressive), 1920x1080 [SAR 1:1 DAR 16:9], 7859 kb/s, 23.98 fps, 23.98 tbr, 24k tbn (default)
  Stream #0:1[0x2](eng): Audio: aac (LC), 48000 Hz, stereo, fltp, 131 kb/s (default)
"""

    def test_facts_are_read_and_compared(self):
        b = compat.banner(self.TEXT)
        self.assertEqual((b["duration 0"], b["stream 0:0 size"], b["stream 0:0 fps"], b["stream 0:1 layout"]), (68.43, "1920x1080", "23.98", "stereo"))
        self.assertTrue(compat.compare_banner(self.TEXT, self.TEXT.replace("ffprobe version 8\n", "").replace(", progressive", ""), {})[0])
        for a, r in (("1920x1080", "1920x1088"), ("23.98 fps", "24 fps"), ("00:01:08.43", "00:01:09.43"), ("Audio: aac", "Audio: mp3")):
            self.assertFalse(compat.compare_banner(self.TEXT, self.TEXT.replace(a, r), {})[0], r)
        # An empty summary (what `retina probe FILE` printed) is a mismatch, not a match.
        self.assertFalse(compat.compare_banner(self.TEXT, "", {})[0])


class Pictures(unittest.TestCase):
    def compare(self, a, b, tol):
        facts = {"streams": [dict(codec_type="video", width=4, height=2)]}
        with mock.patch.object(compat, "probe_json", lambda p: facts), mock.patch.object(compat, "frames_of", lambda p, w, h: a if p == "a.png" else b):
            return compat.compare_visual("a.png", "b.png", tol)

    def test_wrong_colours_fail_though_the_luma_is_the_same(self):
        y, u, v = bytes([90] * 8), bytes([60] * 8), bytes([200] * 8)
        self.assertTrue(self.compare([y + u + v], [y + u + v], {"psnr": 40})[0])
        ok, detail = self.compare([y + u + v], [y + v + u], {"psnr": 30})
        self.assertFalse(ok)
        self.assertIn("U ", detail)

    def test_other_counts_do_not_hide_other_pictures(self):
        good, black = bytes([90] * 24), bytes([0] * 8 + [128] * 16)
        # 48 pictures against one black one.
        for tol in ({"psnr": 30}, {"psnr": 30, "frames_rel": 0.65}, {"psnr": 30, "frames": 50}):
            ok, detail = self.compare([good] * 48, [black], tol)
            self.assertFalse(ok, tol)
            self.assertIn("Y ", detail)
        limit = {"psnr": 30, "frames_rel": 0.65}
        self.assertTrue(self.compare([good] * 94, [good] * 39, limit)[0])
        self.assertFalse(self.compare([good] * 94, [good] * 30, limit)[0])
        self.assertFalse(self.compare([good] * 94, [good] * 38 + [black], limit)[0])
        self.assertFalse(self.compare([good] * 3, [], {"psnr": 30, "frames": 9})[0])


class Oracle(unittest.TestCase):
    REAL = "{0} version 8.0.1 Copyright (c) 2000-2025 the FFmpeg developers\nbuilt with gcc\nlibavcodec     62. 11.100\n"

    def tool(self, d, name, text):
        p = os.path.join(d, name)
        with open(p, "w") as f:
            f.write("#!/bin/sh\ncat <<'X'\n" + text + "X\n")
        os.chmod(p, 0o755)

    @unittest.skipIf(os.name == "nt", "shell scripts")
    def test_only_ffmpeg_is_the_reference(self):
        me = "{0} version 8.0.1-retina Copyright (c) 2000-2025 the FFmpeg developers\nretina 0.8.0\nlibavcodec 62\n"
        for ff, probe, ok in ((self.REAL, self.REAL, True), (me, self.REAL, False), (self.REAL, me, False), ("retina 0.8.0\n", self.REAL, False), ("", self.REAL, False),
                              ("ffmpeg version N-1 someone else\n", self.REAL, False)):
            with tempfile.TemporaryDirectory() as d:
                self.tool(d, "ffmpeg", ff.format("ffmpeg"))
                self.tool(d, "ffprobe", probe.format("ffprobe"))
                with mock.patch.dict(os.environ, {"PATH": d + os.pathsep + "/usr/bin:/bin"}):
                    tools, why = compat.oracle.check("compat.py")
                self.assertEqual(tools is not None, ok, (ff, probe, why))
                if not ok:
                    self.assertIn("PATH=", why)


if __name__ == "__main__":
    unittest.main()
