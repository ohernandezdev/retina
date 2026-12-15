# Hardware decoding with the FFmpeg command line

Measured on 2026-12-13 with `89be8af`.
Host: RTX 5080 (driver 595.112.07, 15.8 GB free) and a Ryzen 7 9800X3D iGPU (Raphael, Mesa 26.2.4 radeonsi).

## Verdict

Hardware decoding is on by default (cargo feature `hwdec`, `default = ["hwdec"]`) and is driven by FFmpeg's own options. Both backends matched FFmpeg's software decoders in the comparison below; repeated H.264 runs on radeonsi can differ on 1–3 B-frames.

- **NVDEC:** H.264, HEVC, VP8, VP9 and AV1, 8 and 10-bit.
- **VA-API:** H.264, HEVC, VP9 and AV1, 8 and 10-bit.

The agent recipe (sample frames, scale to 320 px, tile) is 2–7× faster than `ffmpeg -hwaccel cuda` and 5–13× faster than Retina on the CPU. A machine without a GPU decodes on the CPU.

## Decoder selection in this build

### FFmpeg options
These are input options, as in FFmpeg; placed after `-i` they are refused.

- `-hwaccel auto|cuda|nvdec|vaapi|none`. Other names FFmpeg knows (videotoolbox, d3d11va, qsv, vdpau…) are accepted and decode on the CPU with a note. Unknown names fail with FFmpeg's message.
- `-hwaccel_device`: a CUDA ordinal for NVDEC, a DRM render node for VA-API.
- `-hwaccel_output_format`: accepted, and has no effect on the result. It is documented as follows: Retina's filters run on the CPU and frames always come back to system memory as planar YUV.
- The filters of FFmpeg GPU pipelines are accepted:
  - `scale_cuda`, `scale_npp` and `scale_vaapi` act as `scale`;
  - `hwdownload`, `hwupload` and `hwupload_cuda` pass frames through;
  - `format=nv12|p010` acts as planar 4:2:0.

  So `-hwaccel cuda -hwaccel_output_format cuda … scale_cuda=320:180,hwdownload,format=nv12,tile` works unchanged.
- Without `-hwaccel`, the default is `auto`. The `RETINA_HWDEC` variable sets the default for the other commands (`analyze`, `qa`…).
- **Notes:** `-retina_json` gets `"hwaccel": {"used": [...], "notes": [...]}`. With `-v verbose` the same notes go to stderr. FFmpeg prints nothing like them at its default level.

### GPU-side downscale
If the first filter that touches pixels is `scale`, the decoder scales on the GPU to about 3× the target. That filter may come after picture-blind filters only: `select` without `scene`, `fps`, `trim`, `setpts`, `null`. The CPU `scale` filter then finishes the job at its own quality.

- NVDEC does this in its output stage, VA-API through VPP.
- The `scale` filter keeps its size from configure time, so a smaller picture arriving at it is correct by construction.
- Quality: NVDEC straight to 320 px gave 35 dB against the CPU area filter; through 960 px it gives 54.6 dB.
- Against FFmpeg on the compat rows, prescaling costs 1–2 dB (40–44 dB).

### Backends
**NVDEC** (Linux and Windows) loads `libcuda`/`libnvcuvid` (Windows: `nvcuda.dll`/`nvcuvid.dll`) with `dlopen`/`LoadLibrary`.

**VA-API** (Linux) loads `libva`/`libva-drm`.

- VP9 uses Retina's existing code.
- H.264, HEVC and AV1 are new. They use the cros-codecs parsers (ChromeOS, BSD-3; its H.264 parser and DPB come from the crate).
- **Copies of the cros-codecs HEVC and AV1 parsers** live in `vaapi/cros/`, each with one fix marked `retina:`. Both are bugs in cros-codecs 0.0.6 and still in upstream HEAD:
  - **HEVC:** the slice header held only 32 entry points. WPP at 1080p with 32-pixel CTBs has 33 or more, and it panicked.
  - **AV1:** `setup_past_independence` left the PrevGmParams of ALTREF and parameter 5 at 0. Global motion then came out wrong on every libaom "good" stream (6 dB).
- The libva structures are generated with bindgen 0.73 from libva 2.23 headers (MIT), with layout asserts.
- The context is made at the SPS coded size. radeonsi decodes to the context's size: an `ultrafast` x265 stream with 16-pixel minimum CUs codes 368 lines for 360 and broke at 20 dB until this was fixed.

**Fallback.** These all fall back to the CPU per range, with a note:
- a missing library;
- an unsupported codec or format (VP8 on VA-API, AV1 film grain, 4:2:2/4:4:4, interlaced H.264 on VA-API);
- no video memory;
- a driver error or a panic at any point of a range, flush included.

The range is decoded again from its entry point and pictures already delivered are skipped.

**Not linked:** `ldd` shows no libva, libcuda or NVML (checked by the test-linux job). No new non-Rust dependency.
- New crates: `cros-codecs` 0.0.6 (BSD-3, Linux only, no features: it pulls only `log`).
- The licence notices are in `THIRD_PARTY_LICENSES.txt` §1.12–1.13: cros-codecs, and the libva and nv-codec-headers declarations.

## Speed (fps per codec and backend)

Each figure is `retina [opts] -i clip -an -f null -` against the same `ffmpeg` command, median of 3 runs. CPU arms used 4 threads (`RETINA_THREADS=4`, `-threads 4`). "L" is the load average at the time.

**The host was not idle:** 3–4 other jobs held the load at 10–53 the whole time, and the numbers move with it. Compare within a column, at similar L.

### Full decode to null (front end, 4K)

| config | VP9 4K (714 f) | H.264 4K (714 f) | HEVC 4K (714 f) | AV1 4K 10-bit (1302 f) |
|---|---|---|---|---|
| retina `-hwaccel none` | 85 fps (25.7 s CPU) L19 | 38 fps (30.9 s CPU) L10 | 99 fps (38.1 s CPU) L15 | 38 fps (58.3 s CPU) L22 |
| retina `-hwaccel cuda` | 151 fps (8.1 s CPU, 634 MiB) L24 | 201 fps (6.4 s CPU, 482 MiB) L14 | **361 fps** (4.3 s CPU, 422 MiB) L16 | **170 fps** (18.1 s CPU, 812 MiB) L20 |
| retina `-hwaccel vaapi` | 73 fps (10.3 s CPU) L30 | 121 fps (9.3 s CPU) L12 | 67 fps (9.6 s CPU) L15 | 53 fps (21.8 s CPU) L53 |
| retina `-hwaccel auto` | 88 fps L38 | **365 fps** (6.0 s CPU) L10 | 294 fps L16 | 114 fps L53 |
| ffmpeg CPU | 105 fps (13.9 s CPU) L34 | 120 fps (17.3 s CPU) L10 | 128 fps (16.4 s CPU) L14 | 90 fps (29.8 s CPU) L44 |
| ffmpeg `-hwaccel cuda` (download) | **193 fps** (2.8 s CPU, 544 MiB) L34 | 273 fps (2.4 s CPU, 492 MiB) L10 | 216 fps (3.2 s CPU, 506 MiB) L15 | 101 fps (9.8 s CPU, 1017 MiB) L30 |
| ffmpeg `-hwaccel vaapi` (download) | 58 fps L35 | 170 fps L11 | 82 fps L17 | 36 fps L27 |

Retina beats ffmpeg-cuda on H.264, HEVC and AV1. ffmpeg leads on VP9 under heavy load.

Retina spends about 6–11 ms of CPU per 4K frame after the GPU: splitting NV12 into I420, then the copy into the filter graph's image. ffmpeg spends 2–4 ms. Under a load of 30–40 that CPU work is what limits throughput. In the POC's decode-only measurements, at lower load, NVDEC reached 510–650 fps.

A 12 MB I420 buffer copy per frame remains in this path.

### Agent recipe: `select=not(mod(n,N)),scale=320:-2,tile=4x4`, 16 frames, wall s (CPU s)

| config | VP9 4K | H.264 4K | HEVC 4K | AV1 4K 10-bit |
|---|---|---|---|---|
| retina `none` | 3.53 (17.4) | 6.81 (19.3) | 2.93 (18.6) | 16.16 (46.5) |
| **retina `cuda`** | **1.11 (0.5)** | **0.65 (0.3)** | **0.89 (0.3)** | **1.51 (0.5)** |
| retina `vaapi` | 4.50 (0.6) | 1.73 (0.3) | 2.66 (0.4) | 7.82 (1.0) |
| retina `auto` | 1.36 (0.6) | 0.64 (0.3) | 0.86 (0.3) | 1.87 (0.6) |
| ffmpeg CPU | 9.02 (14.3) | 5.46 (15.9) | 6.28 (17.1) | 12.42 (30.6) |
| ffmpeg `-hwaccel cuda` | 3.48 (2.4) | 1.99 (1.7) | 2.23 (2.0) | 7.64 (4.5) |
| ffmpeg cuda + `scale_cuda` on the GPU | 2.59 (0.9) | 1.53 (0.6) | 1.55 (0.6) | 2.61 (0.6) |
| ffmpeg `-hwaccel vaapi` | 11.50 (7.4) | 5.85 (4.3) | 6.51 (5.1) | 27.75 (13.9) |

The compat harness gives the same picture on its sheet rows: the geometric mean of Retina/FFmpeg time is 0.41 with `auto` and 1.05 on the CPU.

### Decoder throughput alone (load 38, 2 decoders)

On Linux, `cargo run --release --example hwbench -- full FILE` measures the
decoder without the FFmpeg filter graph. The [example](../../crates/retina/examples/hwbench.rs)
also compares decoded pictures against the CPU.

| | VP9 | H.264 | HEVC | AV1 10-bit |
|---|---|---|---|---|
| NVDEC | 216 fps | 172 fps | 154 fps | 208 fps |
| VA-API (iGPU) | 73 fps | 61 fps | 45 fps | 58 fps |

At load ~3–10, an earlier build measured NVDEC at 650/603/448/573 fps and VA-API VP9 at 130 fps. The iGPU's VCN is slower than the CPU decoders for VP9 and HEVC; its value is offload (0.3–1 s of CPU instead of 15–45 s).

## Threshold rule (`-hwaccel auto`)

`auto` uses the GPU when **the decode plan reads at least 256 KiB of compressed data AND decodes at least as many pixels as its codec's threshold**:

| codec | threshold (Mpx) |
|---|---|
| AV1 | 30 |
| H.264 | 60 |
| HEVC | 120 |
| VP9 / VP8 | 200 |

The decode plan counts only the ranges actually decoded, so a seek counts only its GOPs. When the rule chooses the GPU, NVDEC comes first and VA-API second. Otherwise the CPU decodes, with a note such as `auto: vp9 decoded on the CPU: 797 KiB and 24 Mpx to decode, under the GPU threshold`. `RETINA_HWDEC_MIN_BYTES` and `RETINA_HWDEC_MIN_PIXELS` override the thresholds.

Why the rule has this shape:
- Starting the GPU costs about 0.13 s (driver, context, decoder).
- CPU speed differs several-fold by codec: rav1d is the slowest, the VP9 decoders the fastest.
- A single size threshold chose wrong on 4K VP9 at 0.5 s.

The sweep below was measured through the front end at 8 threads, under load 35, median of 3. The per-codec rule picks the faster side in all 10 cases:

| case | CPU | NVDEC | VA-API | rule picks |
|---|---|---|---|---|
| UI capture 720p, 4 s, 17 KiB | **0.07 s** | 0.52 | 0.45 | CPU (bytes) |
| freeze_h264 720p, 105 frames, 1.9 MB | 0.60 | **0.34** (auto) | 0.81 | GPU |
| H.264 1080p 0.25 s (16 Mpx) | **0.14** | 0.25 | 0.08 | CPU |
| H.264 1080p 1 s (124 Mpx) | 0.43 | **0.32** | 0.26 | GPU |
| H.264 1080p 3.4 s | 1.55 | **1.01** | 1.39 | GPU |
| HEVC 1080p 0.5 s (33 Mpx) | **0.16** | 0.36 | 0.24 | CPU |
| VP9 4K 0.1 s (24 Mpx) | 0.23 | 0.27 | 0.18 | CPU |
| VP9 4K 0.5 s (124 Mpx) | **0.23** | 0.36 | 0.37 | CPU |
| VP9 4K 2 s (500 Mpx) | 1.20 | **0.65** | 1.10 | GPU |
| AV1 4K 0.5 s (250 Mpx) | 1.89 | **0.53** | 0.72 | GPU |

The small fixtures use the CPU. The timing test takes the best of three runs.

## VRAM behaviour (shared RTX 5080)

**Before any CUDA context exists,** NVML (`libnvidia-ml`, dlopen) reads free video memory. A context alone takes about 200 MB. NVDEC is declined when free memory is under the decoder's need plus a 256 MiB reserve (`RETINA_HWDEC_VRAM_RESERVE_MIB`). The need is 19 surfaces at the stream size × 1.4, plus 256 MiB for the context. `auto` then tries VA-API, then the CPU. Nothing is ever evicted.

Tested with the reserve set to 15.7 GB, simulating another application holding the card:
- the process never appeared in nvidia-smi (0 MiB);
- `auto` decoded with VA-API, with the note `nvdec: not enough free video memory: 15837 MiB free, a 3840x2160 decoder needs about 571 MiB with the context and 15700 MiB stay free for other programs`;
- `-hwaccel cuda` decoded on the CPU with the same note.

**Surfaces are sized to what is free.** Decode surfaces are the stream's minimum. Output surfaces are 2, or 1 when memory is tight.

**Concurrency is capped.** At most 2 hardware decoders run per process (`RETINA_HWDEC_JOBS`), and a process-wide budget makes a third one wait for memory instead of failing. A decoder that still cannot allocate hands its range to the CPU.

**VA-API never opens the NVIDIA render node.** A CUDA-based VA driver (nvidia-vaapi-driver) would get around the NVML check.

**Measured peaks** (process total, nvidia-smi):
- Retina: 422–812 MiB with 2 decoders (AV1 10-bit is the largest), 436–866 MiB when prescaling.
- ffmpeg-cuda: 492–1209 MiB.

## Correctness

Each check compares the sha256 of every frame (8-bit I420) with ffmpeg's `framehash`. For 10-bit and VP8-on-CPU it compares with Retina's CPU decoder, which rounds 10→8 bits the same way.

| | NVDEC | VA-API |
|---|---|---|
| H.264: x264 B-pyramid 4K, odd 1918×1078, rotated 90°, CQM + weighted prediction, baseline, CAVLC + open GOP, 4 slices + 16 refs, 1080p/720p compat clips | identical | identical |
| HEVC: Main, Main 10, open GOP (CRA/RASL) + weighted prediction, scaling lists + WPP + slices, 6 refs + b-pyramid + AMP, `ultrafast` (16-px CU), 4K, 1080p, odd, rotated 180° | identical | identical |
| VP9: 4K, 60p with alt-ref superframes, odd 1917×1079 | identical | identical |
| VP8 4K | identical | → CPU (note) |
| AV1: 4K 10-bit, odd, rotated 270°, SVT-AV1, libaom good (global motion, warped, LR, CDEF, 2×2 tiles, deep pyramid) | identical | identical |
| AV1 with film grain | identical | → CPU (note); the CPU applies the grain |

The compat suite runs the hardware rows: `hw-sheet-auto`, `hw-sheet-none`, `hw-frame-auto`, `hw-frame-none`, `hw-scdet-auto` and `hw-cuda-pipeline`. The clips are food24, traffic42, h264_1080, hevc_1080, skiing18, iceland and phone_rot90.

- **29 of 29 match the oracle:** 21 PASS, 8 SLOW. The SLOW ones are all `-hwaccel none`: correct, but slower than ffmpeg.
- **Retina's output is byte-identical across `none`, `auto`, `cuda` and `vaapi`.**
- **The oracle's is not:** FFmpeg's GPU path converts NV12 to RGB along a different path, at 41.6 dB from its own CPU output. So the `-hwaccel auto` rows have a lower bound of 40 dB, documented in the corpus.

Tests of the hardware decoder:
- `crates/retina/tests/hwaccel.rs` checks that every backend gives the same picture, that the JSON note is present, that an unknown method fails, and that `-hwaccel` after `-i` is refused.
- Unit tests cover the auto policy, the option names and prescale.
- Both libraries' structure layouts are pinned, including the Windows LLP64 layout.

**Known non-determinism (driver, not Retina):** radeonsi's H.264 decode on this iGPU occasionally differs on 1–3 B-frames in a 714-frame 4K run, roughly 1 run in 4. `ffmpeg -hwaccel vaapi` shows the same on the same file. VP9, HEVC and AV1 were stable across repeated runs.

## Platform status

| platform | status |
|---|---|
| **Linux x86-64** | NVDEC + VA-API, as above. |
| **Windows x86-64** | The LLP64 layout and CPU fallback were tested. NVDEC loads `nvcuda.dll`, `nvcuvid.dll` and `nvml.dll`, but was **not tested on a GPU**. |
| **Windows D3D11VA / D3D12 (AMD/Intel)** | `-hwaccel d3d11va` falls back to the CPU with a note. |
| **macOS (VideoToolbox)** | CPU fallback in this build. See the [subsequent VideoToolbox measurements](macos-arm.md#3-videotoolbox-hardware-decoding) for H.264, HEVC and VP9. The M2 has no AV1 engine. |

## Fallback and limitations

An NVDEC callback error or a failed flush sends the range to the CPU, including the
last 1–2 pictures. The CPU can use the available cores rather than the decoder’s
2 threads. The Windows NVDEC structures use 32-bit `unsigned long` fields. A panic in
a callback becomes a decoder error rather than unwinding through C. VA-API skips
the NVIDIA render node after NVML declines. A backend counts as used only if it decoded a range. Notes appear at
`-v verbose`. After a sequence change VA-API takes the crop from the SPS and skips
HEVC pictures with `pic_output_flag=0`.

- On machines with several GPUs, NVML's index may not be CUDA's ordinal, so the VRAM check could read another card.
- `-hwaccel_device` is fixed per process by the first input.
- The work estimate counts non-reference samples that the decode skips, so `auto` is slightly biased towards the GPU.
- The `Box<State>` aliasing in the NVDEC feed is formally undefined behaviour under Stacked Borrows, with no practical effect.

## Code size

About 3,950 lines of decoder and selection code:

| part | lines |
|---|---|
| NVDEC | 950 |
| VA-API session + VP9 | 850 |
| H.264 | 620 |
| HEVC | 570 |
| AV1 | 370 |
| policy / NVML / dl | 600 |

Plus about 30 in the front end and 70 in the decode reader, the tests and the compat rows. The rest is not hand-written:
- `va_sys.rs` (7,670 lines) is bindgen output;
- the cros-codecs parser copies are 8,311 lines.
