#!/usr/bin/env python3
"""Controls for the repository's scripts, with small shell scripts in place of FFmpeg and
Retina: `python3 scripts/test_scripts.py` (CI runs it in the lint job)."""
import os, subprocess, sys, tempfile, unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import release_notes
import speed
import benchmark_tables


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


if __name__ == "__main__":
    unittest.main()
