# Short-edit playback compatibility test

Run this optional check outside Cargo using Python 3 with PyGObject, GStreamer
(qtdemux, h264parse and avdec_h264), FFmpeg with libx264 and ffprobe.
Save the block as `/tmp/reader_compat.py` and run
`python3 /tmp/reader_compat.py target/release/retina`. Only the reproduction
harness uses external tools. It creates its own temporary media.

Both readers must display all 800 frames at the specified times. In particular,
the last picture starts at 29.980 s and the streams end at 30.000 s. A 25 Hz
media clock used to yield 32 s in FFmpeg while Retina reported PASS. A single
decoder thread limits buffering in GStreamer on these very short segments.

```python
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

import gi

gi.require_version("Gst", "1.0")
from gi.repository import Gst

Gst.init(None)
binary = str(Path(sys.argv[1]).resolve())


def retina(*args):
    return json.loads(subprocess.check_output([binary, *args, "--json"], env=dict(os.environ, PATH="")))


def gst_times():
    pipeline = Gst.parse_launch(
        "filesrc location=loop.mp4 ! qtdemux name=q q.audio_0 ! queue ! fakesink sync=false "
        "q.video_0 ! queue ! h264parse ! avdec_h264 max-threads=1 ! appsink sync=false name=sink"
    )
    sink = pipeline.get_by_name("sink")
    pipeline.set_state(Gst.State.PLAYING)
    try:
        while sample := sink.emit("try-pull-sample", 5 * Gst.SECOND):
            t = sample.get_segment().to_running_time(Gst.Format.TIME, sample.get_buffer().pts)
            if t != Gst.CLOCK_TIME_NONE:
                yield t / Gst.SECOND
        assert sink.get_property("eos"), "GStreamer stalled"
    finally:
        pipeline.set_state(Gst.State.NULL)


with tempfile.TemporaryDirectory() as tmp:
    os.chdir(tmp)
    subprocess.run([
        "ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=25:duration=4",
        "-f", "lavfi", "-i", "sine=frequency=997:sample_rate=48000:duration=4",
        "-c:v", "libx264", "-video_track_timescale", "25", "-c:a", "aac", "base.mp4",
    ], check=True)
    retina("trim", "base.mp4", "--end", "0.3", "-o", "part.mp4")
    retina("concat", *(["part.mp4"] * 100), "-o", "loop.mp4")
    qa = retina("qa", "loop.mp4")
    assert qa["status"] == "PASS" and qa["video"]["duration_s"] == qa["audio"]["duration_s"] == 30, qa
    ff = json.loads(subprocess.check_output([
        "ffprobe", "-v", "error", "-select_streams", "v", "-show_entries",
        "frame=pts_time:stream=duration", "-of", "json", "loop.mp4",
    ]))
    assert float(ff["streams"][0]["duration"]) == 30, ff["streams"]
    for reader, times in [("FFmpeg", [float(f["pts_time"]) for f in ff["frames"]]), ("GStreamer", list(gst_times()))]:
        assert len(times) == 800, (reader, len(times))
        for i, time in enumerate(times):
            expected = (i // 8) * 0.3 + (i % 8) / 25
            assert abs(time - expected) < 1e-6, (reader, i, time, expected)
        print(reader, len(times), times[-1])
```
