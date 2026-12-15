#!/usr/bin/env python3
"""Regenerate the benchmark tables and README compatibility result from the published data."""
import csv
import json
import re
import statistics
from pathlib import Path

DOCS = Path(__file__).resolve().parents[1] / "docs"
DATA = DOCS / "benchmark"
PAGE = DOCS / "BENCHMARK.md"
README = DOCS.parent / "README.md"
MATCH = ("PASS", "SLOW")


def speed(ratio):
    if ratio > 1.05:
        return f"**{ratio - 1:.0%} slower**"
    if ratio >= 0.95:
        return "about the same"
    return f"{1 / ratio:.1f}× faster" if ratio > 0.1 else f"{1 / ratio:.0f}× faster"


def table(headers, rows):
    def line(values):
        return "| " + " | ".join(map(str, values)) + " |"
    return "\n".join([line(headers), line(["---"] * len(headers)), *map(line, rows)])


def results(data):
    def pair(key, fmt):
        return [fmt(x) for x in data[key][:2]]

    rows = []
    for key, label in [("acc_corr", "corrected"), ("acc_frozen", "original")]:
        r, f, low, high = data[key]
        verdict = "No clear difference" if low <= 0 <= high else f"{(r - f) * 100:+.1f} pp"
        rows.append([f"Accuracy, {label} labels", f"{r:.1%}", f"{f:.1%}", verdict])
    rows.append(["Tokens, total", *pair("tok_total", lambda n: f"{n / 1e6:.2f} M"),
                 f"{1 - data['tok_ratio'][0]:.1%} fewer tokens"])
    rows.append(["Tokens, median per run", *pair("tok_median", lambda n: f"{n / 1000:.1f} k"), ""])
    wall, low, high = data["wall_ratio_cal"]
    result = "No clear difference" if low <= 1 <= high else f"{speed(wall)} in total"
    rows.append(["Wall time, median per run", *pair("wall_median", lambda n: f"{n:.1f} s"), result])
    rows.append(["Timeouts", *pair("timeouts", lambda n: f"{n} / {data['n'] * 2}"), ""])
    rows.append(["Turns, median", *pair("turns" if "turns" in data else "turns_median", lambda n: f"{n:g}"), ""])
    r, f = data["cost"]
    rows.append(["Cost at list price", f"${r:.2f}", f"${f:.2f}", f"{1 - r / f:.0%} cheaper"])
    return table([f"All {data['n']} questions", "Retina", "FFmpeg", "Retina vs FFmpeg"], rows)


def by_type(gpu):
    rows = []
    for name, data in gpu["types"].items():
        scores = [f"{data['acc_' + arm]:.1%} ({data['acc_' + arm + '_frozen']:.1%})" for arm in "rf"]
        rows.append([f"{name} ({data['n']})", *scores, f"{1 - data['tok_r'] / data['tok_f']:.0%} fewer tokens",
                     speed(data["wall_r"] / data["wall_f"] / gpu["calibration"]["factor"])])
    return table(["Type (questions)", "Retina accuracy", "FFmpeg accuracy", "Retina tokens", "Retina speed"], rows)


def measurements():
    with (DATA / "compat-times.csv").open() as f:
        runs = list(csv.DictReader(f))
    if any(r["status"] not in (*MATCH, "DEVIATION", "REFUSED") for r in runs):
        raise ValueError("The benchmark claims no unmatched cases; check the compatibility report")
    return runs


def slower(runs):
    return sum(float(r["wall_retina"]) > float(r["wall_ffmpeg"]) for r in runs if r["status"] in MATCH)


def readme():
    runs = measurements()
    matches = sum(r["status"] in MATCH for r in runs)
    deviations = sum(r["status"] == "DEVIATION" for r in runs)
    refused = sum(r["status"] == "REFUSED" for r in runs)
    report = "docs/bench/compat-fast.md"
    result = (f"[{len(runs)} cases against FFmpeg 8.0.1]({report}): {matches} matched within tolerance, "
              f"[{deviations} had documented differences]({report}#the-{deviations}-documented-differences) "
              f"and [{refused} were refused as expected]({report}#the-{refused}-expected-refusals). "
              f"[FFmpeg was faster in {slower(runs)} matching cases]({report}#matching-cases-where-ffmpeg-was-faster).")
    before, after = re.split(r"^\[\d+ cases against FFmpeg .+$", README.read_text(), flags=re.M)
    return before + result + after


def compatibility():
    report = (DOCS / "bench/compat-fast.md").read_text()
    tasks = dict(re.findall(r"^\| (\d+) \| ([^|]+) \|", report, re.M))
    cases = [r for r in measurements() if r["row"] != "0"]
    if set(tasks) != {r["row"] for r in cases}:
        raise ValueError("Task list and timing data disagree")

    def row(name, runs):
        ratios = [float(r["wall_retina"]) / float(r["wall_ffmpeg"]) for r in runs if r["status"] in MATCH]
        counts = [str(len(ratios)) if len(ratios) == len(runs) else f"{len(ratios)} of {len(runs)}"]
        for status, label in [("DEVIATION", "documented"), ("REFUSED", "refused")]:
            n = sum(r["status"] == status for r in runs)
            if n:
                counts.append(f"{n} {label}")
        return [name, len(runs), ", ".join(counts), speed(statistics.median(ratios))]

    rows = [row(name, [r for r in cases if r["row"] == k]) for k, name in tasks.items()]
    rows.append(row("**All tasks**", cases))
    return (table(["Task", "Cases", "Same output as FFmpeg", "Speed"], rows)
            + f"\n\n[FFmpeg was faster in {slower(cases)} matching task cases]"
              "(bench/compat-fast.md#matching-cases-where-ffmpeg-was-faster).")


def timings():
    with (DATA / "speed-medians.csv").open() as f:
        runs = list(csv.DictReader(f))
    rows, seconds = [], []
    for r in runs:
        ff, cpu, auto = (float(r[key]) for key in ("ffmpeg", "cpu", "auto"))
        name = f"{r['codec']} {r['job']}"
        rows.append([r["threads"], name, speed(cpu / ff), speed(auto / ff)])
        seconds.append([r["threads"], name, f"{ff:.2f}", f"{cpu:.2f}", f"{auto:.2f}"])
    yield "linux", table(["Threads", "4K job", "Retina CPU vs FFmpeg", "Retina default vs FFmpeg"], rows)
    yield "seconds", table(["Threads", "4K job", "FFmpeg", "Retina CPU", "Retina default"], seconds)
    apple = {}
    with (DATA / "apple-medians.csv").open() as f:
        for r in csv.DictReader(f):
            apple.setdefault(r["codec"], {})[r["job"]] = speed(float(r["cpu"]) / float(r["ffmpeg"]))
    yield "apple", table(["M2 Pro CPU", "Decode", "Sheet", "`scdet`", "`blackdetect`"],
                         [[codec, *(jobs[k] for k in ("decode", "sheet", "scdet", "blackdetect"))]
                          for codec, jobs in apple.items()])


def generate():
    gpu = json.loads((DATA / "agent-r2-results.json").read_text())
    cpu = json.loads((DATA / "agent-cpu-summary.json").read_text())
    tables = {"gpu": results(gpu["all"]), "cpu": results(cpu), "types": by_type(gpu),
              "compat": compatibility(), **dict(timings())}
    text = PAGE.read_text()
    for name, value in tables.items():
        start = f"<!-- table: {name} -->"
        before, after = text.split(start)
        _, tail = after.split("<!-- end table -->", 1)
        text = f"{before}{start}\n{value}\n<!-- end table -->{tail}"
    return text


if __name__ == "__main__":
    PAGE.write_text(generate())
    README.write_text(readme())
