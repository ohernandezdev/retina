# Retina Motion

**Proposed roadmap · 12 milestones · Engine first, then the agent skill**

Scroll through a 3D scene, stop halfway and reverse. The opening and closing screenshots can both look right. Did the camera jump on the way back? Did the title disappear behind the canvas? Did the recorder drop frames while the page kept drawing?

Retina Motion would help an agent answer those questions, show a short sequence of evidence and replay the same interaction after a fix. A blind benchmark would test whether this workflow uses fewer tokens at comparable accuracy.

[Engine](#phase-1--motion-engine) · [Capture and skill](#phase-2--capture-and-skill) · [Automatic selection](#how-automatic-selection-would-work) · [Review guide](#how-to-review-motion) · [Blind benchmark](#rm-12--run-a-blind-comparison)

## What exists today

[Retina](../README.md) already inspects recorded video and extracts timestamped sheets and crops. See the [CLI reference](REFERENCE.md) for those commands. The session format, motion measurements, capture integrations and agent skill described below are planned. Each milestone is open until its implementation and repeatable checks are available.

A development preview of the RM-01 session reader is in the source tree. It is `retina motion validate` with the [motion/0.1 format](motion-session.md) and the [RM-01 baseline](../bench/motion/rm01/README.md). No release includes it.

A development preview of RM-02 is in the source tree too. It is `retina motion cadence` and `retina motion overhead` ([timing and recording quality](motion-session.md#timing-and-recording-quality-motion-cadence)), with [labelled synthetic controls](../bench/motion/rm02/README.md) and the shared [repeat details](repeat-details.md) of `qa`, `analyze` and `inspect`. No release includes it.

A development preview of RM-03 is in the source tree too. It is `retina motion regions` ([global and regional motion](motion-session.md#global-and-regional-motion-motion-regions)), with [synthetic scenes and their exported truth](../bench/motion/rm03/README.md) and a comparison of block matching and optical flow. No release includes it.

A development preview of RM-04 is in the source tree too. It is `retina motion track` ([region tracks and discontinuities](motion-session.md#region-tracks-and-discontinuities-motion-track)), with [synthetic controls, their separate truth, matching rules and acceptance criteria](../bench/motion/rm04/README.md). No release includes it.

A development preview of RM-05 is in the source tree too. It is `retina motion index` and `retina motion query` ([a local index and evidence within a budget](motion-session.md#a-local-index-and-evidence-within-a-budget-motion-index-motion-query)), with [synthetic controls, their separate truth, matching rules, acceptance criteria and measured costs](../bench/motion/rm05/README.md). The evidence request below runs as `retina motion query --request`. No release includes it.

A development preview of RM-06 is in the source tree too. It is `retina motion review`, `retina motion compare` and `retina motion contract` ([versioned CLI and JSON contract](motion-contract.md)), with [synthetic controls, their separate truth, matching rules, acceptance criteria and measured results](../bench/motion/rm06/README.md) and a small standalone consumer, `scripts/motion_consumer.py`, that uses only that contract. The contract is versioned (`/1`) and tested, and the checkpoint is demonstrated on synthetic inputs only. It is source only: no release includes it.

## One recording, several questions

The proposed workflow has four steps.

1. A controller performs a flow and records the time of each action it can observe. A recorder captures the target. These can be different tools.
2. The engine aligns the video, actions and optional timing data. It records gaps and uncertainty, measures motion and builds a local index.
3. The skill requests evidence by action, time range or region. It can ask for more detail without sending the entire flow to a model.
4. The reviewer checks intent and reports findings. After a change, the controller replays the flow and the engine compares the two runs.

The planned engine would also accept a local video on its own. Attributing visible changes to an input, an application stall or a capture gap may require an action trace or timing data.

## Phase 1 — Motion engine

Each step builds on the previous one. The engine must work on saved media without a running browser, a model or an API key.

### RM-01 · Define a session and a baseline

- [ ] Specify a versioned manifest for media, clocks, optional actions, regions, telemetry and capture scope. Keep original presentation timestamps. Distinguish missing measurements from zero.
- **Done when** fixtures validate video without a trace, variable frame rate and an offset action clock, and reject malformed input. Record expected time ranges, clean controls and the baseline results for a pinned Retina build.

### RM-02 · Measure timing and recording quality

- [ ] Align action time to media time with explicit anchors and an error bound. Measure gaps, repeated frames, stalls, clock drift and capture coverage. Compare instrumented runs with and without recording.
- **Done when** tests distinguish a deliberate hold, an application stall and a recorder gap where telemetry permits. With only ambiguous pixels, report an unknown cause.

### RM-03 · Separate camera motion from local motion

- [ ] Compare block matching and optical flow for speed, memory and displacement error. Estimate global motion in the image, then measure residual motion in regions. Perspective changes and parallax can make a single global estimate unreliable. Keep confidence and visibility with each estimate.
- **Done when** a repeatable test reports direction and magnitude errors for a pan, zoom, scroll, partial occlusion and a small moving subject against a moving background.

### RM-04 · Track regions and detect discontinuities

- [ ] Track position, scale and visibility through ordered frames. Measure changes in velocity and acceleration. Flag candidate jumps, flashes and disappearances with a time interval and bounding region.
- **Done when** labeled cases measure localization error and false alarms separately for hard cuts, dissolves, still titles, intentional overshoot, reversals and occlusions. Break tracks across cuts when identity is uncertain.

### RM-05 · Query a recording within a budget

- [ ] Index the session locally. Retrieve by action, time or region. Prioritize a small overview, critical transitions and ordered crops around suspected issues. Reserve coverage for transitions that raised no alerts.
- **Done when** repeated queries reuse the index, changed inputs or analysis settings invalidate it, and requests respect image and byte limits. Report what was sampled, what was omitted and which window to inspect next. Measure model tokens separately.

### RM-06 · Compare runs and stabilize the interface

- [ ] Align two runs by matching actions or explicit markers. Compare elapsed time as well as action-relative trajectories. Keep differences in viewport, scale and capture mode visible. Publish a versioned CLI and JSON contract for consumers.
- **Done when** contract tests cover a fixed defect, a new regression and two incomparable recordings. Document exit codes, unknown fields, missing capabilities and compatibility across versions.

**Engine checkpoint.** Before building the skill, demonstrate that a separate tool can ingest a saved session, retrieve evidence and verify a correction through the documented interface.

## Phase 2 — Capture and skill

### RM-07 · Select compatible tools automatically

- [ ] Discover project hints and live targets separately. Ask each adapter what it can control, capture, export and measure. Provide a dry run, a plain-language selection reason and explicit overrides.
- **Done when** a test matrix covers mixed repositories, multiple windows, unavailable tools and denied permissions. Identical inputs give the same choice. Ambiguity never starts a recording.

### RM-08 · Replay browser interactions

- [ ] Start with Playwright. Record clicks, drags, scrolling, pauses and direction changes. Probe Chrome, Claude Code browser tools and Orca for individual capabilities. Pair a controller with a separate authorized recorder when needed.
- **Done when** a DOM transition and a WebGL scene can be replayed in both directions. Verify action alignment, recording coverage and the file import path when an integration only controls the page.

### RM-09 · Accept game, 3D and desktop sources

- [ ] Test Unity Editor recordings, Blender renders and viewport playback, scoped window capture and local video import. Label offline renders and live sessions separately.
- **Done when** each supported route has a repeatable example and a record of available measurements. Denied access stops capture. Use offline renders to assess trajectory and live telemetry to measure interactive frame rate.

### RM-10 · Package the skill and review guide

- [ ] Ship installation instructions, capability checks, capture recipes, progressive queries and review rules. Support a local report before any model receives media. Include a way to ask for a different source or a tighter budget.
- **Done when** a fresh install can review a sample flow and produce a bounded report with replay steps, evidence and confidence. Separate reproducible defects, design suggestions and inconclusive findings.

### RM-11 · Pilot fixes on real projects

- [ ] Exercise an animated portfolio, a game and an animation sequence. Replay an affected interaction before and after a controlled fix. Check nearby transitions for regressions.
- **Done when** a human reviewer can verify each result from the evidence and reproduce it. Keep private recordings local. Use cleared footage for public demonstrations.

### RM-12 · Run a blind comparison

- [ ] Compare screenshots, ordinary video review and Retina Motion on the same tasks with the same model and interaction budget. Hold out evaluation cases from tuning. Withhold defect labels from the model and hide the review method from scorers where practical. Include clean flows and report failures.
- **Done when** others can repeat the protocol and inspect per-flow results, detection precision and recall, false alarms, timing error in defect localization, coverage, wall time, capture overhead and actual billed input tokens where available. Report uncertainty and missing measurements. Document installation and tested compatibility.

## How automatic selection would work

**What is running?** A project file suggests a technology. A live target identifies what the user wants to inspect. A Three.js project can run in a browser, a Unity project can export to the web, and a Blender folder can contain a finished movie.

**What can we actually observe?** Choose the controller and recorder separately. Prefer an explicit source. Otherwise match the requested target and question to authorized capabilities, timing fidelity and capture cost. If the choice is ambiguous, ask which target to use. If recording is unavailable, accept an exported file.

| Target or input | First route to test | Evidence limit |
| --- | --- | --- |
| Saved video or image sequence | Import locally with timing metadata | Input events require a separate trace. A sequence needs a time base. |
| Web, GSAP, Three.js or WebGL | [Playwright video](https://playwright.dev/docs/videos) and [trace](https://playwright.dev/docs/trace-viewer), plus browser timing where available | Display cadence requires timing evidence beyond the recording. |
| Existing Chrome, Claude Code or Orca session | Probe the selected tab and available bridge. Use a permitted recorder or file export. | Verify video capture separately from browser control. A GIF may omit timing detail. |
| Unity | [Unity Recorder](https://docs.unity3d.com/Packages/com.unity.recorder@5.1/manual/index.html) in the Editor when installed, otherwise capture a permitted player window or import a file | A fixed-step recording may hide runtime stalls. |
| Blender | Rendered frames for animation continuity, live viewport capture for playback | Rendering time and playback time answer different questions. |
| Other desktop applications | User-selected window or exported clip | Without application timing, report visual symptoms only. |

Capture only the chosen target and interval. Stop on permission loss. Keep raw media and indexes local by default. Omit typed secrets and unrelated windows. If an adapter is unavailable, stop or ask for another source. Keep capture scoped to the authorized target.

## How to review motion

Start with the intended behavior. Review a short sequence before, during and after each critical action, even when the automatic checks are quiet.

| Question | Evidence to inspect | Common false alarm |
| --- | --- | --- |
| Did the camera jump on reversal? | Input direction, global trajectory and consecutive frames around the turn | Authored easing or a deliberate cut |
| Did the UI stop responding? | Action time, first visible change, frame gaps and [browser timing](https://developer.chrome.com/docs/web-platform/long-animation-frames) | Dropped capture frames |
| Did a game object disappear? | Region track, visibility and neighboring objects | Occlusion or a valid despawn |
| Did an animation change scale abruptly? | Scale over time, camera motion and a local sequence | Intentional squash and stretch |

**Example review.** On reverse scroll, the title disappears while the camera continues moving. Inspect the title crop and the full scene around the reversal. Replay at the same viewport and scroll speed. If the recording has a gap there, gather another run before attributing the issue to the page.

Here is an evidence request for that example. The times and limits illustrate a possible budget. The RM-05 preview reads it as is (`retina gen --scenario motion-rm05 --seed 1 --out rm05` writes it beside a synthetic session); the interface of the later commands is defined in [RM-06](#rm-06--compare-runs-and-stabilize-the-interface) and [the contract](motion-contract.md).

```json
{
  "session": "portfolio-run-02",
  "action": "reverse-scroll-1",
  "window_ms_relative_to_action": [-250, 500],
  "region": "title",
  "include": ["scene_overview", "ordered_crops", "timing_gaps"],
  "budget": { "max_images": 3, "max_bytes": 750000 }
}
```

Report the action, expected behavior, observed interval, region, evidence files, confidence, alternative explanations and replay steps. Mark unobserved intervals and use “insufficient evidence” when the available evidence cannot settle a finding.

## Research question

Can action-aligned motion measurements help agents detect more temporal defects per token? TempGlitch benchmarks temporal glitch detection in gameplay videos. The planned Retina Motion benchmark will test the question on the workflows above and report tradeoffs, including cases where screenshots work better. [TempGlitch paper](https://arxiv.org/abs/2605.21443)
