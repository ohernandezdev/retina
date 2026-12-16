# Retina 0.8.2

This patch reduces false visual discontinuity warnings and lowers QA's thumbnail
processing and buffering costs.

- **Visual discontinuities.** QA now looks for a subject that changes size or
  position through a cut or short blend while nearby textured detail stays in
  place. This helps filter out ordinary dissolves and caption fades. Some text
  cards fading over sparse backgrounds may still trigger false positives.
- **Full analysis.** Confirmed changes appear in `visual_discontinuities`.
  Full analyze keeps unconfirmed localized cuts and blends in
  `localized_transitions` for review.
- **QA performance.** QA reuses scaler weights and frame differences and queues
  fewer thumbnails. It keeps the same thumbnail resolution and repeat and
  judder measurements. Performance varies with the input, hardware and system load.

The [installation guide](INSTALL.md) covers Homebrew and the release archives
for macOS on Apple Silicon and Intel, Linux x86-64, and Windows x86-64.
