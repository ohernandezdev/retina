#!/usr/bin/env python3
"""The tables of docs/bench/compat-fast.md from a run's JSON: compat.py --json run.json, then
report.py run.json."""
import argparse, csv, json, math, statistics

TASKS = {1: "Understand a video", 2: "Find events", 3: "Build LLM context", 4: "Audio for speech-to-text", 5: "Measure audio", 6: "Edit",
         7: "Change the aspect", 8: "Overlay", 9: "Encode a render", 10: "Compose", 11: "Transitions", 12: "Normalise and mix", 13: "Export",
         14: "QA a render", 0: "Fuzz regressions"}
SAME = ("PASS", "SLOW")


def causes():
    import os, tomllib
    here, out = os.path.dirname(os.path.abspath(__file__)), {}
    for f in ("corpus.toml", "regressions.toml"):
        for c in tomllib.load(open(os.path.join(here, f), "rb"))["case"]:
            out[c["id"]] = c.get("deviation", "")
    return out


def row(name, rs):
    same = [r for r in rs if r["status"] in SAME]
    dev = [r for r in rs if r["status"] == "DEVIATION"]
    no = [r for r in rs if r["status"] == "REFUSED"]
    slow = [r for r in rs if r.get("timing")]
    ratios = [r["ratio"] for r in same if r.get("ratio")]
    tf, tr = sum(r.get("tok_ffmpeg") or 0 for r in rs), sum(r.get("tok_retina") or 0 for r in rs)
    return (f"| {name} | {len(rs)} | {len(same)} | {len(dev)} | {len(no)} | {len(rs) - len(same) - len(dev) - len(no)} | "
            f"{statistics.median(ratios) if ratios else 0:.2f} | {len(slow)} | {tr / tf if tf else 0:.2f} |")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run")
    parser.add_argument("--timings", help="also export the individual measurements for the benchmark tables")
    args = parser.parse_args()
    with open(args.run) as f:
        rs = json.load(f)
    why = causes()
    if args.timings:
        with open(args.timings, "w", newline="") as f:
            writer = csv.DictWriter(f, ["id", "row", "status", "wall_ffmpeg", "wall_retina"],
                                    extrasaction="ignore", lineterminator="\n")
            writer.writeheader()
            writer.writerows(rs)
    counts = {key: sum(r["status"] == key for r in rs) for key in (*SAME, "DEVIATION", "REFUSED")}
    print(f"## Result: {len(rs)} cases, {counts['PASS'] + counts['SLOW']} same output as FFmpeg, "
          f"{counts['DEVIATION']} documented differences, {counts['REFUSED']} refused, {len(rs) - sum(counts.values())} not matched\n")
    print("| # | Task | Cases | Same as FFmpeg | Documented difference | Refused, exit 69 | Not matched | Median speed ratio | Slower than limit | Token proxy |")
    print("|---|---|---|---|---|---|---|---|---|---|")
    for k, name in TASKS.items():
        print(row(f"{k or '–'} | {name}", [r for r in rs if r["row"] == k]))
    print(row("| **All**", rs))
    good = [r["ratio"] for r in rs if r["status"] in SAME and r.get("ratio")]
    print(f"\nGeometric mean of the speed ratio over the matching cases: {math.exp(sum(map(math.log, good)) / len(good)):.2f}.\n")
    slower = sorted((r for r in rs if r["status"] in SAME and r["ratio"] > 1), key=lambda r: -r["ratio"])
    late = sum(bool(r.get("timing")) for r in rs)
    print("## Matching cases where FFmpeg was faster\n")
    print(f"All {len(slower)} matching cases that took longer are listed, including short commands "
          f"below the timing threshold. Of the {late} cases over their time limit, "
          f"{counts['SLOW']} matched and {late - counts['SLOW']} had a documented difference.\n")
    print("| Case | Task | Clip | Retina / FFmpeg | FFmpeg, s | Output check |\n|---|---|---|---|---|---|")
    for r in slower:
        detail = r["detail"].split(";")[0][:90].replace("|", r"\|")
        print(f"| `{r['id']}` | {TASKS[r['row']]} | `{r['clip']}` | {r['ratio']:.4f} | {r['wall_ffmpeg']:.3f} | {detail} |")
    print(f"\n## The {counts['DEVIATION']} documented differences\n")
    print("| Case | Task | Clip | Cause (as written in the case) | Over time limit? |\n|---|---|---|---|---|")
    for r in sorted((r for r in rs if r["status"] == "DEVIATION"), key=lambda r: (r["row"], r["id"])):
        cause = why[r["id"]].replace("|", r"\|")
        print(f"| `{r['id']}` | {TASKS[r['row']]} | `{r['clip']}` | {cause} | {'Yes' if r.get('timing') else 'No'} |")
    print(f"\n## The {counts['REFUSED']} expected refusals\n")
    print("| Case | Task | Diagnostic excerpt (exit 69) |\n|---|---|---|")
    for r in sorted((r for r in rs if r["status"] == "REFUSED"), key=lambda r: (r["row"], r["id"])):
        reason = r["detail"].split("unsupported: ")[-1].replace("|", r"\|")
        print(f"| `{r['id']}` | {TASKS[r['row']]} | {reason} |")


if __name__ == "__main__":
    main()
