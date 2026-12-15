# What “no FFmpeg code” covers

Retina's own source is [MIT-licensed](../LICENSE). An engineering review found no
FFmpeg code or headers in that source. The binary does not link, load or start
FFmpeg. The compatibility and timing tools run FFmpeg separately as a reference.

This claim does **not** cover third-party code. See [ACKNOWLEDGEMENTS.md](../ACKNOWLEDGEMENTS.md),
particularly the note on `rust_h265`, whose source describes parts as ports of or
modelled on FFmpeg. [Third-party licence texts](../THIRD_PARTY_LICENSES.txt) apply
to the respective components. Codec patents may apply separately.

## How output was matched

The filter implementations were written from behaviour specifications, published
algorithms, user documentation and black-box runs of the `ffmpeg` executable.
Tests compare pixels, samples, logs and metadata. The scaler's 8×8 dither table
has the **same 64 values** as FFmpeg's: they were recovered by measuring output
thresholds at two signal levels, not copied from source. The [reference
vectors](../crates/retina/tests/fixtures/filters/README.md) include both measurements.

Matching behaviour does not mean every output is identical. In a comparison
with FFmpeg 8.0.1, 79 of 108 filter cases were byte-identical. For example,
`xfade` matched luma but not chroma (FFmpeg uses 4:4:4), `sidechaincompress`
and `loudnorm` differed by up to one 16-bit sample unit, and a fade to white
scored 48.01 dB. See the [compatibility suite](bench/compat-fast.md) for the
separate comparison of whole commands.

## Limits of the assessment

Some specifications paraphrased FFmpeg's operation order (channel mixing, `atempo`,
frame synchronisation and `cropdetect`) and retained names such as `fade_gain`,
`frand`, `ssim_db`, `Sustain` and `Release`; the authors of `xfade` and the token
parser may have seen earlier derived code, and the `loudnorm` author saw part of it.
Other points of judgement are the identical dither data and the scaler coefficients
from an earlier implementation checked against the binary rather than measured individually.

This is an engineering assessment, **not a legal opinion**.
