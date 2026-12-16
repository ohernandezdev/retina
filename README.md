# Retina

**FFmpeg's command line, built for AI agents.**

![Retina vs FFmpeg, each bounce one full run in real time on 30 s of 4K VP9, CPU only, 8 threads: 16-frame storyboard 2.9× faster, Scan for cuts 2.3× faster, Decode every frame 2.6× faster.](docs/assets/hero.gif)

![Summary of the agent benchmark: 31% fewer tokens. Accuracy held: 97.8% vs 95.6%. About 3 times faster with a GPU. Retina chooses GPU or CPU decoding automatically.](docs/assets/summary.gif)

Retina with a GPU vs CPU-only FFmpeg: Claude used **31% fewer tokens** and finished **about 3× faster** across [45 questions about 4K video](docs/BENCHMARK.md), with no clear difference in accuracy.

**Homebrew** on macOS (Apple Silicon and Intel) and Linux x86-64 installs the binary and puts `SKILL.md` in the formula's `share/retina/` folder.

```sh
brew install ohernandezdev/tap/retina
```

**[Agent installer](https://ohernandezdev.github.io/retina/#install)** installs the binary and skill together. Release archives cover Linux x86-64, macOS (Apple Silicon and Intel), and Windows x86-64. For Claude Code on Linux or macOS, download and review [install.sh](https://ohernandezdev.github.io/retina/install.sh), then run:

```sh
sh install.sh claude
```

**Build from source** · [Binaries and build requirements](docs/INSTALL.md) · [Try the five-second clip](#spot-the-flash)

```sh
cargo install --locked --git https://github.com/ohernandezdev/retina retina
```

Write the FFmpeg command you already know. Use `retina` for `ffmpeg` and `retina probe` for `ffprobe`. One binary in Rust and C; Retina's own code is MIT. It does not link, load or call FFmpeg.

<sub>Median of 5 runs, FFmpeg 8.0.1, CPU only ([speed report](docs/bench/speed-final.md#speed-8-threads)).</sub>

## What Retina adds to FFmpeg

- **Skip work between thumbnails.** A 16-tile sheet from 30 s of 4K VP9 took [0.50 s vs FFmpeg's 1.45 s](docs/bench/speed-final.md#speed-8-threads) on CPU. `select`, `fps`, `trim` and `-frames:v` can skip groups of frames.
- **Pick the decoder automatically.** A sheet from 60 s of 4K HEVC took [0.29 s vs CPU-only FFmpeg's 1.05 s](docs/bench/speed-final.md#speed-8-threads). Retina chooses CPU or GPU by codec, thread count and job size.
- **Read times, not logs.** `-retina_json events.json` records when your detectors find scene changes, black frames, freezes or silence. Use `-y` to replace an [existing report](docs/REFERENCE.md#where-outputs-go).
- **Fix a command instead of retrying.** Retina names an unknown FFmpeg option or filter and exits `69`. [Some flags have no effect](docs/REFERENCE.md#ffmpeg-command-line-options-without-effect-and-refused-ones). `-tune film` warns by default.
- **Skim long videos.** `retina analyze` made [4 sheets from 49 minutes of 720p AV1 in 2.8 s](docs/bench/long-video.md#2026-12-15-key-frame-scans-cpu-or-gpu) on 16 CPU threads. Key frames only.
- **Give your agent the recipes.** Install the [Retina skill](skills/retina/SKILL.md) after the binary:

```sh
npx skills add ohernandezdev/retina
```

## Spot the flash

Something vanishes in [five seconds of footage from Segovia](docs/assets/try.mp4). Download the clip and put 16 consecutive frames on one sheet:

```sh
curl -fL https://raw.githubusercontent.com/ohernandezdev/retina/main/docs/assets/try.mp4 -o try.mp4
retina -y -ss 1.55 -i try.mp4 -vf "scale=400:-2,tile=4x4" -frames:v 1 clues.png
```

Open `clues.png` or paste this into Claude Code, Codex or Cursor:

```plaintext
Read clues.png left to right, top to bottom. Each tile is the next frame.
What disappears? How many frames is it gone? What stays visible?
Point to the tiles before, during and after the flash.
```

<details><summary>Check your answer against the original frames</summary>

**The aqueduct disappears for one frame. The title stays.** These times are from the original film, not the excerpt.

![Aqueduct at 9.567 s, title on black at 9.600 s, aqueduct again at 9.633 s.](docs/assets/segovia.png)

Sampling once a second would miss it. [`scdet` flags the change at 9.600 s](docs/CASE_STUDIES.md#1-does-the-title-drop-out-over-segovia) but misses the return. The pictures show both.

</details>

<details><summary>See scene changes as JSON</summary>

For the [full 4K film](docs/FOOTAGE.md), scan the first 15 seconds. `jq` shows the first two events, with times in seconds.

```sh
retina -v error -an -t 15 -i Xx-5LK-nin8.webm -vf scale=480:-2,scdet=threshold=10 -retina_json events.json -f null - && jq '.events[:2][] | {filter, time}' events.json
```

```text
{
  "filter": "scdet",
  "time": 0.1
}
{
  "filter": "scdet",
  "time": 9.6
}
```

</details>

<a name="measured-against-ffmpeg"></a>

## The agent benchmark

Claude Code with Sonnet 5.5 answered each question twice per setup. Both guides taught sheets and crops. Claude chose the commands.

| Setup | Total tokens | Total time | Accuracy |
|---|---:|---|---:|
| FFmpeg CPU | 6.93M | Baseline | 95.6% |
| [Retina CPU-only](docs/bench/agentbench-cpu.md) | 5.14M (26% fewer) | No clear difference | 95.6% |
| [Retina with a GPU](docs/bench/agentbench-gpu-r2.md) | 4.75M (31% fewer) | 3.1× faster | 97.8% |

The corrected scores showed [no clear difference in accuracy](docs/BENCHMARK.md#how-to-read-it). These runs used earlier builds. The harness and answer key aren't public yet.

Retina's guide was tuned after earlier mistakes on some of the benchmark questions. Only Retina had GPU access, and GPU decoding accounted for [about 80% of the time saved](docs/bench/agentbench-cpu.md).

### Compatibility run of 2026-12-15

[415 cases against FFmpeg 8.0.1](docs/bench/compat-fast.md): 379 matched within tolerance, [28 had documented differences](docs/bench/compat-fast.md#the-28-documented-differences) and [8 were refused as expected](docs/bench/compat-fast.md#the-8-expected-refusals). [FFmpeg was faster in 36 matching cases](docs/bench/compat-fast.md#matching-cases-where-ffmpeg-was-faster).

## Where FFmpeg is still ahead

Retina was [**18% slower**](docs/bench/speed-final.md#speed-16-threads-decode-and-scdet) decoding HEVC on 16 CPU threads. FFmpeg also won [HEVC and AV1 CPU decoding on the M2 Pro](docs/bench/macos-arm.md#2-arm-cpu-speed). Keep FFmpeg for x264, AV1 or MP3 encoding. Retina's `-c:v libx264` uses [OpenH264](docs/bench/hyperframes.md). `-c:a aac` uses VisualOn. `libfdk_aac` is unavailable. Check `retina -encoders` for your build.

`retina probe -show_streams` lists [every stream](docs/REFERENCE.md#streams). Select a second audio track or a subtitle for output and Retina names it and exits `69`.

With encoded video, Retina [refuses copied audio](docs/REFERENCE.md#stream-copy) alongside `-shortest`, `-frames:v` or `-fs` (exit `69`). Use `-c:a aac -shortest` to end the audio with a frame-limited video.

Try your everyday FFmpeg command. [Tell us if Retina gets it wrong](https://github.com/ohernandezdev/retina/issues).

[Reference](docs/REFERENCE.md) · [Six examples](docs/CASE_STUDIES.md) · [Method](docs/BENCHMARK.md) · [Every question](docs/benchmark/agent-r2-questions.md) · [Speed and memory](docs/bench/speed-final.md)

The [Retina Motion roadmap](docs/retina-motion.md) proposes a motion analysis engine and an agent skill for reviewing recordings of interactive experiences and verifying fixes.

## Credits and licence

Footage in the clip and stills: [Segovia Spain 4k Drone](https://www.youtube.com/watch?v=Xx-5LK-nin8) by dr0nArt3 · [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). Cut, scaled and labelled.

Retina's own code is [MIT-licensed](LICENSE) and contains no FFmpeg code. [Third-party libraries have their own licences and origins](ACKNOWLEDGEMENTS.md). [Licence texts](THIRD_PARTY_LICENSES.txt). Codec patents may apply.
