# Retina 0.8.1

This patch improves render QA, full video analysis, and support for lossless masters and stills.

- **Localized discontinuities.** QA and full analysis report short cuts or blends where part
  of the picture changes and nearby textured detail stays in place. These observations can
  also flag deliberate overlays or localized edits. The detector relies on luma and needs
  surrounding frames for context.
- **Repeated frames.** QA and full analysis use the same picture measurements. QA warns
  about judder when at least five runs shorter than half a second reach 3% of the combined
  motion and short-repeat counts. The analyze summary and `stutter_totals` count every run.
  The `stutters` list shows up to 20 of the longest runs.
- **Stable shot lists.** Analyze returns `"shots": []` when no shots are listed. Large shot
  lists can still go into a separate file.
- **Native FFV1 decoding.** QA can check FFV1 Matroska masters with grayscale or planar
  YCbCr at 8–16 bits. Supported chroma layouts are 4:2:0, 4:2:2, and 4:4:4.
  FFV1 encoding, RGB and alpha layouts, and FFV1 in other containers are outside this support.
  The decoder is written in Rust and adds no FFmpeg or libav dependency.
- **Standalone PNG probe.** `retina probe` reads PNG stream metadata and validates the
  picture. Animated PNG remains unsupported.

The [installation guide](INSTALL.md) covers Homebrew and the release archives for macOS
on Apple Silicon and Intel, Linux x86-64, and Windows x86-64.
