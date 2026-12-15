#!/usr/bin/env python3
"""Run a command under a memory limit and a time limit, so that a test can fail but cannot take
the computer down (an FFmpeg graph that waits for the end of an endless source took 57 GB).

As a module: `run(argv, ...)`. As a command, for shell scripts:

    scripts/guard.py [--memory 8G] [--timeout 900] -- COMMAND [ARGUMENT...]

Memory is what the command and all its child processes hold (anonymous memory, swap and the
largest shared memory, not files in the page cache) plus the output captured from them. It is read
20 times a second, from /proc on Linux and from `ps` elsewhere. All the commands that one script
runs at the same time share one limit; over it, the largest one is stopped with its children. The
default is 8 GiB, or three quarters of the computer's memory when that is less; RETINA_TEST_MEMORY
(`4G`, `512M`) changes it. It needs no systemd and no root. Windows has neither /proc nor `ps`: only
the time limit applies there.

A command stopped here has `limit` set (a text that says which limit); it did not end by itself, so
its output is not a result. Exit status as a command: the command's own; 124 at the time limit,
137 at the memory limit."""
import argparse, os, re, shutil, signal, subprocess, sys, threading, time
from types import SimpleNamespace

TIMEOUT = 900.0  # seconds
EVERY = 0.05  # seconds between two looks
PROC = os.path.isdir("/proc/self/task")
PS = None if PROC else shutil.which("ps")


def size(text):
    """Bytes of `8G`, `512M` or a plain number of bytes."""
    m = re.fullmatch(r"(\d+(?:\.\d+)?)([KMG]?)(?:i?B)?", text.strip(), re.I)
    if not m or float(m[1]) <= 0:
        raise ValueError(f"not a memory size: {text!r} (write 8G or 512M)")
    return int(float(m[1]) * 1024 ** " KMG".index(m[2].upper() or " "))


def default_limit():
    if os.environ.get("RETINA_TEST_MEMORY"):
        return size(os.environ["RETINA_TEST_MEMORY"])
    try:
        whole = os.sysconf("SC_PAGE_SIZE") * os.sysconf("SC_PHYS_PAGES")
    except (AttributeError, OSError, ValueError):
        return 8 << 30
    return min(8 << 30, whole * 3 // 4)


def memory_is_watched():
    return bool(PROC or PS)


def processes(root):
    """[(pid, private bytes, shared memory bytes)] of `root` and everything below it."""
    out, todo = [], [root]
    if not PROC:
        text = subprocess.run([PS, "-axo", "pid=,ppid=,rss="], capture_output=True, text=True).stdout
        rows = [tuple(map(int, l.split())) for l in text.splitlines() if len(l.split()) == 3]
        while todo:
            pid = todo.pop()
            out += [(p, rss * 1024, 0) for p, _, rss in rows if p == pid]
            todo += [p for p, parent, _ in rows if parent == pid]
        return out
    while todo:
        pid = todo.pop()
        try:
            for t in os.listdir(f"/proc/{pid}/task"):
                try:
                    with open(f"/proc/{pid}/task/{t}/children") as f:
                        todo += map(int, f.read().split())
                except OSError:  # the thread ended
                    pass
            with open(f"/proc/{pid}/status") as f:
                kb = dict(re.findall(r"^(RssAnon|RssShmem|VmSwap):\s+(\d+)", f.read(), re.M))
        except OSError:  # the process ended
            continue
        kb = {k: int(v) * 1024 for k, v in kb.items()}
        out.append((pid, kb.get("RssAnon", 0) + kb.get("VmSwap", 0), kb.get("RssShmem", 0)))
    return out


def gib(n):
    return f"{n / (1 << 30):.2f} GiB"


class Watch:
    """One thread that looks at every running command."""

    def __init__(self):
        self.lock, self.jobs, self.thread = threading.Lock(), [], None

    def add(self, job):
        with self.lock:
            self.jobs.append(job)
            if self.thread is None:
                self.thread = threading.Thread(target=self.loop, daemon=True)
                self.thread.start()

    def remove(self, job):
        with self.lock:
            self.jobs.remove(job)

    def loop(self):
        while True:
            with self.lock:
                if not self.jobs:
                    self.thread = None
                    return
                jobs = list(self.jobs)
            try:
                self.look(jobs)
            except Exception as e:  # a watch that does not work is not a limit: stop
                for j in jobs:
                    j.kind, j.limit = "memory", f"a memory watch that failed ({e!r})"
                    self.stop(j)
            time.sleep(EVERY)

    def look(self, jobs):
        for j in jobs:
            tree = processes(j.pid) if memory_is_watched() else []
            j.size = sum(p[1] for p in tree) + max((p[2] for p in tree), default=0) + sum(map(len, j.parts))
            j.peak = max(j.peak, j.size)
            if j.limit:
                self.kill(j)  # children that appeared meanwhile
            elif time.monotonic() > j.deadline:
                j.kind, j.limit = "time", f"the time limit ({j.timeout:g} s)"
                self.kill(j)
        most = max(jobs, key=lambda j: j.size)
        used = sum(j.size for j in jobs)
        if used > most.memory and not most.limit:
            rest = f", {gib(used)} with the commands beside it" if len(jobs) > 1 else ""
            most.kind, most.limit = "memory", f"the memory limit ({gib(most.memory)}): it held {gib(most.size)}{rest}"
            self.kill(most)

    @staticmethod
    def kill(job):
        for pid in [p[0] for p in processes(job.pid)][::-1] if memory_is_watched() else []:
            if pid != job.pid:
                try:
                    os.kill(pid, signal.SIGKILL)
                except OSError:
                    pass
        Watch.stop(job)

    @staticmethod
    def stop(job):
        with job.lock:
            if job.done:  # reaped: its number may be another process's
                return
            if hasattr(os, "waitid"):
                os.kill(job.pid, signal.SIGKILL)  # not p.kill(): that may reap it before run() does
            else:
                job.p.kill()


WATCH = Watch()
_wrapper = None


def wrapper():
    """Linux: the command dies with this script, however the script ends."""
    global _wrapper
    if _wrapper is None:
        w = ["setpriv", "--pdeathsig", "KILL"] if PROC and shutil.which("setpriv") else []
        _wrapper = w if w and subprocess.run([*w, "true"], capture_output=True).returncode == 0 else []
    return _wrapper


def run(argv, *, cwd=None, env=None, timeout=None, memory=None, capture=True, stdin=subprocess.DEVNULL):
    """The command's end: returncode (negative: a signal), stdout and stderr (bytes; empty without
    `capture`), wall (s), peak (bytes the watch saw), maxrss (bytes of its largest process) and
    limit (None, or which limit stopped it) with kind ("time" or "memory")."""
    pipe = subprocess.PIPE if capture else None
    t0 = time.perf_counter()
    p = subprocess.Popen([*wrapper(), *argv], cwd=cwd, env=env, stdin=stdin, stdout=pipe, stderr=pipe)
    timeout = TIMEOUT if timeout is None else timeout
    job = SimpleNamespace(p=p, pid=p.pid, timeout=timeout, deadline=time.monotonic() + timeout, memory=memory or default_limit(), size=0, peak=0,
                          kind=None, limit=None, parts=[], lock=threading.Lock(), done=False)
    got = {}

    def read(name, f):
        parts = got[name] = []
        while True:
            b = f.read1(1 << 20)
            if not b:
                return
            parts.append(b)
            job.parts.append(b)
    readers = [threading.Thread(target=read, args=(n, f), daemon=True) for n, f in (("stdout", p.stdout), ("stderr", p.stderr)) if f]
    for r in readers:
        r.start()
    WATCH.add(job)
    maxrss = 0
    try:
        if hasattr(os, "waitid"):
            os.waitid(os.P_PID, p.pid, os.WEXITED | os.WNOWAIT)
            wall = time.perf_counter() - t0
            with job.lock:
                job.done = True
                _, status, ru = os.wait4(p.pid, 0)
            p.returncode = os.waitstatus_to_exitcode(status)
            maxrss = ru.ru_maxrss * (1 if sys.platform == "darwin" else 1024)
        else:
            p.wait()
            wall = time.perf_counter() - t0
            job.done = True
        for r in readers:
            r.join(10)
    except BaseException:
        WATCH.kill(job)
        raise
    finally:
        WATCH.remove(job)
    for f in (p.stdout, p.stderr):
        if f and not any(r.is_alive() for r in readers):
            f.close()
    out = {n: b"".join(got.get(n, [])) for n in ("stdout", "stderr")}
    return SimpleNamespace(returncode=p.returncode, wall=wall, peak=max(job.peak, 0), maxrss=maxrss, limit=job.limit, kind=job.kind, **out)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--memory", type=size, help="8G, 512M (default: RETINA_TEST_MEMORY, else 8G)")
    ap.add_argument("--timeout", type=float, default=TIMEOUT, help="seconds (default: %(default)s)")
    ap.add_argument("command", nargs="+")
    a = ap.parse_args()
    r = run(a.command, timeout=a.timeout, memory=a.memory, capture=False, stdin=None)
    if r.limit:
        print(f"guard: {a.command[0]} was stopped at {r.limit}", file=sys.stderr)
        return 124 if r.kind == "time" else 137
    return r.returncode if r.returncode >= 0 else 128 - r.returncode


if __name__ == "__main__":
    sys.exit(main())
