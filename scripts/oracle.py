"""The reference tools of the comparisons: are `ffmpeg` and `ffprobe` FFmpeg's? Retina answers to
both names (docs/INSTALL.md), and compared with itself it always matches."""
import re, shutil, subprocess

HOW = """The comparison needs the real FFmpeg 8 tools first on PATH, for this command only:
  PATH=/usr/bin:$PATH {command}
(put the directory that holds FFmpeg's ffmpeg and ffprobe in place of /usr/bin;
`type -a ffmpeg` lists every ffmpeg on PATH, and `ffmpeg -version` of the right one starts with
"ffmpeg version" and names the FFmpeg developers)."""


def banner(path):
    """The first lines of `path -version`; empty when it does not run."""
    try:
        r = subprocess.run([path, "-version"], capture_output=True, text=True, timeout=30, errors="replace")
    except (OSError, subprocess.TimeoutExpired):
        return ""
    return r.stdout


def problem(name, text):
    """Why a version banner is not the tool `name` of FFmpeg; None when it is. FFmpeg's banner names the
    tool, its developers and its libraries; Retina's (also a copy or another build of it) says
    retina."""
    first = (text.splitlines() or [""])[0]
    if re.search("retina", text, re.I):
        return f"is Retina ({first.strip()})"
    if not re.match(rf"{name} version \S+ Copyright \(c\) \d{{4}}-\d{{4}} the FFmpeg developers", first) or "libavcodec" not in text:
        return f"does not say it is FFmpeg (-version: {first.strip()[:100] or 'nothing'})"
    return None


def check(command, names=("ffmpeg", "ffprobe")):
    """({name: {path, version}}, None), or (None, why the run cannot start)."""
    tools, bad = {}, []
    for n in names:
        path = shutil.which(n)
        if not path:
            bad.append(f"{n} is not on PATH")
            continue
        text = banner(path)
        why = problem(n, text)
        if why:
            bad.append(f"{path} {why}")
        tools[n] = dict(path=path, version=(text.splitlines() or [""])[0])
    if bad:
        return None, "; ".join(bad) + "\n" + HOW.format(command=command)
    return tools, None
