#!/usr/bin/env python3
"""Key-to-frame latency of the terminal app, measured from outside through a pseudo-terminal.

    scripts/typing-latency.py [options] path/to/matrix-rat

Starts `matrix-rat --demo` in a pty of a given size, with HOME and the XDG folders in a
fresh temporary folder (removed afterwards), answers the questions the app asks the
terminal at start like a terminal would, waits for the first frame and for the app to go
quiet, and types characters into the composer one at a time. For each key it records the
time from writing the key to the end of the frame that shows it, the bytes the app wrote
for it, and how many reads it took to get them.

Where a frame ends is told in two ways, both reported for every key:
- sync: the end of a synchronized update (CSI ? 2026 l). Since 1.7.0 every frame is
  wrapped in one; 1.6.2 and older have none, and then this column stays empty.
- quiet: the last output before none came for --quiet-ms. Works for every version; the
  wait itself is not counted.

Reads are a proxy for the app's flushes only: the kernel hands a pty's output over in
pieces of at most 4 KiB, and two writes that follow each other closely arrive in one
read. --strace FILE counts the app's own writes (strace must be on PATH; it slows the
app's system calls, so that run's times are not comparable).

It reads nothing of the user's: the app runs on its demo data and never connects.
Standard library only; Linux.
"""

from __future__ import annotations

import argparse
import bisect
import fcntl
import itertools
import json
import os
import random
import re
import select
import shutil
import signal
import statistics
import struct
import subprocess
import sys
import tempfile
import termios
import time
from dataclasses import dataclass, field

SYNC_BEGIN = b"\x1b[?2026h"
SYNC_END = b"\x1b[?2026l"
CTRL_DOWN = b"\x1b[1;5B"
ALT_3 = b"\x1b3"
PASTE_BEGIN = b"\x1b[200~"
PASTE_END = b"\x1b[201~"
TYPED = b"abcdefghijklmnopqrstuvwxyz"
# What a read keeps of the one before it: a marker cut by a read boundary is then found
# whole, and one already found whole cannot be found again.
MARK_CARRY = len(SYNC_BEGIN) - 1
# More than the questions at start, less than any first frame.
FIRST_FRAME_BYTES = 1024
FILLER = "the quick brown rat jumps over the lazy cat and types a long draft "

# The questions the app asks at start (engine/src/shell/terminal/termquery.rs), with what
# a terminal answers. Which ones are answered depends on --graphics.
QUERIES = [
    ("graphics", re.compile(rb"\x1b_G([^\x1b;]*a=q[^\x1b;]*);[^\x1b]*\x1b\\")),
    ("keyboard", re.compile(rb"\x1b\[\?u")),
    ("cell", re.compile(rb"\x1b\[16t")),
    ("background", re.compile(rb"\x1b\]11;\?(?:\x1b\\|\x07)")),
    ("scheme", re.compile(rb"\x1b\[\?996n")),
    ("cursor", re.compile(rb"\x1b\[6n")),
    # Device attributes last: every terminal answers it, so the app stops waiting then.
    ("attributes", re.compile(rb"\x1b\[0?c")),
]
# The longest question, so one split over two reads is still found.
QUERY_TAIL = 256


class Answers:
    """Answers the terminal questions found in the app's output, each once, in order."""

    def __init__(self, graphics: str, cell: tuple[int, int]):
        self.graphics = graphics
        self.cell = cell
        self.tail = b""
        self.offset = 0
        self.seen: set[tuple[str, int]] = set()
        self.asked: list[str] = []

    def answer(self, kind: str, match: re.Match[bytes]) -> bytes:
        if self.graphics == "none":
            return b""
        width, height = self.cell
        if kind == "graphics":
            if self.graphics != "kitty":
                return b""
            image = re.search(rb"i=(\d+)", match.group(1))
            return b"\x1b_Gi=" + (image.group(1) if image else b"1") + b";OK\x1b\\"
        return {
            "keyboard": b"\x1b[?0u",
            "cell": b"\x1b[6;%d;%dt" % (height, width),
            "background": b"\x1b]11;rgb:1e1e/1e1e/2e2e\x1b\\",
            "scheme": b"\x1b[?997;1n",
            "cursor": b"\x1b[1;1R",
            "attributes": b"\x1b[?62;22c",
        }[kind]

    def feed(self, data: bytes) -> bytes:
        text = self.tail + data
        start = self.offset - len(self.tail)
        found = []
        for kind, pattern in QUERIES:
            for match in pattern.finditer(text):
                at = start + match.start()
                if (kind, at) not in self.seen:
                    self.seen.add((kind, at))
                    found.append((at, kind, match))
        found.sort(key=lambda item: item[0])
        reply = b""
        for _, kind, match in found:
            self.asked.append(kind)
            reply += self.answer(kind, match)
        self.offset += len(data)
        self.tail = text[-QUERY_TAIL:]
        return reply


@dataclass
class Chunk:
    ns: int
    data: bytes


@dataclass
class Key:
    """What one typed key caused, times in microseconds from writing it."""

    first_us: float
    quiet_us: float
    sync_us: float | None
    bytes: int
    reads: int
    frames: int
    seen: bool
    # A frame whose end came in a read of its own, after the read with its cells.
    split: bool
    # From the read before the frame's end to the read with it.
    tail_gap_us: float | None
    wall: float


ESCAPE = re.compile(
    rb"\x1b\[[0-?]*[ -/]*[@-~]"  # CSI
    rb"|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)"  # OSC
    rb"|\x1b_[^\x1b]*\x1b\\"  # APC (kitty graphics)
    rb"|\x1b[^\[\]_]"  # two-byte escapes
    rb"|[\x00-\x1f\x7f]"  # other control characters
)


def visible(data: bytes) -> bytes:
    """Output without its escape sequences: h, l and m end some of every frame's own."""
    return ESCAPE.sub(b"", data)


def find_marks(chunks: list[Chunk], marker: bytes) -> list[tuple[int, int]]:
    """Where a marker begins in the joined output of some reads, with the read that
    completes it (a marker may be cut by a read boundary)."""
    ends = list(itertools.accumulate(len(c.data) for c in chunks))
    data = b"".join(c.data for c in chunks)
    found = []
    at = data.find(marker)
    while at >= 0:
        found.append((at, bisect.bisect_right(ends, at + len(marker) - 1)))
        at = data.find(marker, at + len(marker))
    return found


def spell(data: bytes) -> str:
    """The escape sequences of some output spelled out, the text between them only
    counted (it is the demo's, but a frame's text says nothing about its timing)."""
    words = []
    at = 0
    for match in ESCAPE.finditer(data):
        if match.start() > at:
            words.append(f"<text {len(data[at:match.start()].decode('utf-8', 'replace'))}>")
        seq = match.group()
        if seq.startswith(b"\x1b["):
            words.append("CSI " + seq[2:].decode("ascii", "replace"))
        elif seq.startswith(b"\x1b]"):
            words.append("OSC " + seq[2:].split(b";")[0].decode("ascii", "replace") + ";…")
        elif seq.startswith(b"\x1b_"):
            words.append(f"APC {seq[2:3].decode('ascii', 'replace')}<{len(seq)} bytes>")
        elif seq.startswith(b"\x1b"):
            words.append("ESC " + seq[1:].decode("ascii", "replace"))
        else:
            words.append(f"^{chr(seq[0] ^ 0x40)}")
        at = match.end()
    if at < len(data):
        words.append(f"<text {len(data[at:].decode('utf-8', 'replace'))}>")
    # Runs of the same word, once with a count.
    out = []
    for word in words:
        if out and out[-1][0] == word:
            out[-1][1] += 1
        else:
            out.append([word, 1])
    return " ".join(w if n == 1 else f"{w} x{n}" for w, n in out)


def cpu_seconds(pid: int) -> float:
    """User and system time of a process and all its threads so far (0 if gone)."""
    try:
        with open(f"/proc/{pid}/stat", encoding="ascii") as stat:
            fields = stat.read().rsplit(")", 1)[1].split()
    except OSError:
        return 0.0
    # utime and stime are the 14th and 15th fields; the split above starts at the 3rd.
    return (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")


def take_tty() -> None:
    # The child's stdin is the pty's other end: it becomes the controlling terminal, as
    # in a terminal emulator, so the app can open /dev/tty and gets SIGWINCH.
    fcntl.ioctl(0, termios.TIOCSCTTY, 0)


class App:
    def __init__(self, command: list[str], cols: int, rows: int, cell: tuple[int, int],
                 graphics: str, home: str, dump=None):
        size = struct.pack("HHHH", rows, cols, cols * cell[0], rows * cell[1])
        env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": home,
            "XDG_CONFIG_HOME": os.path.join(home, "config"),
            "XDG_DATA_HOME": os.path.join(home, "data"),
            "XDG_CACHE_HOME": os.path.join(home, "cache"),
            "XDG_STATE_HOME": os.path.join(home, "state"),
            "XDG_RUNTIME_DIR": os.path.join(home, "run"),
            "TERM": "xterm-256color",
            "COLORTERM": "truecolor",
            "TERM_PROGRAM": "ghostty",
            "LANG": "C.UTF-8",
        }
        self.fd = None
        master, slave = os.openpty()
        try:
            fcntl.ioctl(slave, termios.TIOCSWINSZ, size)
            os.makedirs(env["XDG_RUNTIME_DIR"], mode=0o700)
            self.proc = subprocess.Popen(
                command, stdin=slave, stdout=slave, stderr=slave, env=env, cwd=home,
                start_new_session=True, preexec_fn=take_tty, close_fds=True)
        except BaseException:
            os.close(master)
            raise
        finally:
            os.close(slave)
        os.set_blocking(master, False)
        self.fd = master
        self.answers = Answers(graphics, cell)
        self.dump = dump
        self.total = 0
        self.sync = False
        self.carry = b""
        self.recent = b""
        # The app asks only at start: answering is turned off for the measured keys so
        # the search for questions costs nothing then.
        self.answering = True

    def read(self) -> Chunk | None:
        try:
            data = os.read(self.fd, 1 << 16)
        except BlockingIOError:
            return None
        except OSError as err:
            raise EOFError("the app's terminal closed") from err
        if not data:
            raise EOFError("the app's terminal closed")
        chunk = Chunk(time.perf_counter_ns(), data)
        self.total += len(data)
        # This read with the end of the one before: what collect looks for markers in.
        self.recent = self.carry + data
        self.carry = self.recent[-MARK_CARRY:]
        if SYNC_BEGIN in self.recent:
            self.sync = True
        if self.dump:
            self.dump.write(data)
        if self.answering:
            reply = self.answers.feed(data)
            if reply:
                os.write(self.fd, reply)
        return chunk

    def collect(self, quiet: float, limit: float, first: float = 0.0,
                frame_end: bool = False) -> list[Chunk]:
        """Reads until no output came for `quiet` seconds. With `first`, waits that long
        for the first output before going quiet counts; with `frame_end`, a frame that
        has begun is read to its end first. Never longer than `limit`."""
        chunks: list[Chunk] = []
        start = time.perf_counter()
        last = start
        open_frame = False
        while True:
            now = time.perf_counter()
            if now - start >= limit:
                break
            if chunks or not first:
                wait = last + quiet - now
                if wait <= 0 and not (frame_end and open_frame):
                    break
                wait = max(wait, 0.0005)
            else:
                wait = start + first - now
                if wait <= 0:
                    break
            wait = min(wait, start + limit - now)
            ready, _, _ = select.select([self.fd], [], [], wait)
            if not ready:
                if frame_end and open_frame and chunks and now - last > 1.0:
                    break
                continue
            chunk = self.read()
            if chunk is None:
                continue
            chunks.append(chunk)
            last = time.perf_counter()
            if frame_end:
                data = self.recent
                begin = data.rfind(SYNC_BEGIN)
                end = data.rfind(SYNC_END)
                if begin > end:
                    open_frame = True
                elif end >= 0:
                    open_frame = False
        return chunks

    def write(self, data: bytes) -> int:
        start = time.perf_counter_ns()
        view = memoryview(data)
        while view:
            try:
                n = os.write(self.fd, view)
            except BlockingIOError:
                select.select([], [self.fd], [], 0.01)
                continue
            view = view[n:]
        return start

    def stop(self) -> None:
        if self.proc.poll() is None:
            # The whole group: under --strace the app is strace's child.
            os.killpg(self.proc.pid, signal.SIGTERM)
            deadline = time.perf_counter() + 5
            while self.proc.poll() is None and time.perf_counter() < deadline:
                try:
                    self.collect(0.05, 0.2)
                except EOFError:
                    break
            if self.proc.poll() is None:
                os.killpg(self.proc.pid, signal.SIGKILL)
        self.close()

    def close(self) -> None:
        """Kills what is left of the app and closes the terminal; again does nothing."""
        if self.proc.poll() is None:
            os.killpg(self.proc.pid, signal.SIGKILL)
        self.proc.wait()
        if self.fd is not None:
            os.close(self.fd)
            self.fd = None


def analyse_key(t0: int, chunks: list[Chunk], char: bytes, wall: float) -> Key:
    us = lambda ns: (ns - t0) / 1000  # noqa: E731
    if not chunks:
        return Key(float("nan"), float("nan"), None, 0, 0, 0, False, False, None, wall)
    data = b"".join(c.data for c in chunks)
    # The end of the first frame that shows the key (else of the first frame), and how
    # that frame came in. Found in the joined output: a marker may be cut by a read.
    sync_us = None
    split = False
    tail_gap = None
    ends = iter(find_marks(chunks, SYNC_END))
    end = (-1, -1)
    for begin, began in find_marks(chunks, SYNC_BEGIN):
        if begin < end[0]:
            continue
        end = next((e for e in ends if e[0] > begin), None)
        if end is None:
            break
        shows = char in visible(data[begin + len(SYNC_BEGIN):end[0]])
        if shows or sync_us is None:
            index = end[1]
            sync_us = us(chunks[index].ns)
            split = index > began
            tail_gap = (chunks[index].ns - chunks[index - 1].ns) / 1000 if split else None
        if shows:
            break
    return Key(
        first_us=us(chunks[0].ns),
        quiet_us=us(chunks[-1].ns),
        sync_us=sync_us,
        bytes=len(data),
        reads=len(chunks),
        frames=data.count(SYNC_END),
        seen=char in visible(data),
        split=split,
        tail_gap_us=tail_gap,
        wall=wall,
    )


def summary(values: list[float]) -> dict[str, float]:
    values = sorted(v for v in values if v is not None and v == v)
    if not values:
        return {}
    p95 = values[min(len(values) - 1, max(0, -(-95 * len(values) // 100) - 1))]
    return {"median": statistics.median(values), "p95": p95, "max": values[-1],
            "mean": statistics.fmean(values), "n": len(values)}


@dataclass
class Run:
    label: str
    sync: bool
    graphics_asked: list[str]
    startup_s: float
    idle_bytes_per_s: float
    keys: list[Key] = field(default_factory=list)
    # The app's CPU time over the wall time of the single keys: near 1 means its loop
    # spins (and then every key is seen at once, whatever wakes it).
    cpu_share: float | None = None
    burst: dict = field(default_factory=dict)
    strace: dict = field(default_factory=dict)

    def report(self) -> dict:
        return {
            "label": self.label,
            "sync": self.sync,
            "asked": self.graphics_asked,
            "startup_s": round(self.startup_s, 3),
            "idle_bytes_per_s": round(self.idle_bytes_per_s, 1),
            "keys": len(self.keys),
            "unseen": sum(not k.seen for k in self.keys),
            "sync_us": summary([k.sync_us for k in self.keys]),
            "quiet_us": summary([k.quiet_us for k in self.keys]),
            "first_us": summary([k.first_us for k in self.keys]),
            "bytes": summary([k.bytes for k in self.keys]),
            "reads": summary([k.reads for k in self.keys]),
            "frames": summary([k.frames for k in self.keys]),
            "split_frames": sum(k.split for k in self.keys),
            "cpu_share": None if self.cpu_share is None else round(self.cpu_share, 3),
            "tail_gap_us": summary([k.tail_gap_us for k in self.keys]),
            "burst": self.burst,
            "strace": self.strace,
        }


def strace_writes(path: str, marks: list[tuple[float, float]]) -> dict:
    """Counts the app's writes to the terminal (fd 1) per key from an strace log made with
    -ttt, and the time from a key's first write to its last."""
    line = re.compile(r"^(\d+)\s+(\d+\.\d+)\s+(write|writev)\((\d+),.*= (-?\d+)")
    writes = []
    with open(path, encoding="utf-8", errors="replace") as log:
        for text in log:
            m = line.match(text)
            if m and m.group(4) == "1" and int(m.group(5)) > 0:
                writes.append((float(m.group(2)), int(m.group(5))))
    per_key, spans = [], []
    for start, end in marks:
        inside = [w for w in writes if start <= w[0] < end]
        per_key.append(len(inside))
        if len(inside) > 1:
            spans.append((inside[-1][0] - inside[0][0]) * 1e6)
    return {"writes_per_key": summary(per_key), "first_to_last_write_us": summary(spans),
            "keys_with_one_write": sum(n == 1 for n in per_key),
            "keys_with_two_writes": sum(n == 2 for n in per_key)}


def one_run(args, label: str) -> Run:
    cols, rows = (int(x) for x in args.size.lower().split("x"))
    cell = tuple(int(x) for x in args.cell.lower().split("x"))
    home = tempfile.mkdtemp(prefix="typing-latency-")
    strace_log = os.path.join(home, "strace.log") if args.strace else None
    # The app starts in its temporary HOME: a relative path would be looked up there.
    command = [os.path.abspath(args.binary), "--demo"]
    if strace_log:
        command = ["strace", "-f", "-qq", "-ttt", "-e", "trace=write,writev", "-e",
                   "signal=none", "-o", strace_log] + command
    dump = None
    app = None
    try:
        dump = open(args.dump, "wb") if args.dump else None
        app = App(command, cols, rows, cell, args.graphics, home, dump)
        started = time.perf_counter()
        # The questions come first and may go unanswered for a second (--graphics none):
        # the first frame is more than they are.
        for _ in range(5):
            app.collect(args.idle_ms / 1000, 30, first=10, frame_end=True)
            if app.total >= FIRST_FRAME_BYTES:
                break
        startup = time.perf_counter() - started
        if app.total < FIRST_FRAME_BYTES:
            raise RuntimeError("the app drew no frame")
        idle = app.collect(1.0, 1.0)
        idle_bytes = sum(len(c.data) for c in idle)
        if args.room:
            needle = args.room.encode()
            for _ in range(args.room_tries):
                app.write(CTRL_DOWN)
                data = b"".join(c.data for c in app.collect(
                    args.idle_ms / 1000, 10, first=2, frame_end=True))
                if needle in data:
                    break
            else:
                raise RuntimeError("no room shows the text given with --room")
            app.write(ALT_3)
            app.collect(args.idle_ms / 1000, 10, first=1, frame_end=True)
        if args.long:
            text = (FILLER * (args.long // len(FILLER) + 1))[: args.long].encode()
            app.write(PASTE_BEGIN + text + PASTE_END)
            app.collect(args.idle_ms / 1000, 30, first=5, frame_end=True)
        app.answering = False
        run = Run(label, app.sync, app.answers.asked, startup, idle_bytes)
        jitter = random.Random(args.seed)
        marks = []
        # Under strace the process started is strace, not the app.
        app_pid = None if args.strace else app.proc.pid
        cpu_start = cpu_seconds(app_pid) if app_pid else 0.0
        wall_start = time.perf_counter()
        for i in range(args.keys):
            char = TYPED[i % len(TYPED):][:1]
            # Quiet before each key, so its frame is the next one; with --jitter-ms a
            # random wait more, so keys fall at any phase of a timer in the app, as a
            # person's do.
            app.collect(args.pause_ms / 1000, 2)
            if args.jitter_ms:
                app.collect(jitter.uniform(0, args.jitter_ms) / 1000, 2)
            wall = time.time()
            t0 = app.write(char)
            chunks = app.collect(args.quiet_ms / 1000, 5, first=3, frame_end=app.sync)
            run.keys.append(analyse_key(t0, chunks, char, wall))
            marks.append((wall, time.time()))
            if args.show_key == i + 1:
                print(f"key {i + 1} ({char.decode()}), written at 0 us:")
                for chunk in chunks:
                    print(f"  +{(chunk.ns - t0) / 1000:9.1f} us {len(chunk.data):6d} B: "
                          f"{spell(chunk.data)}")
        wall = time.perf_counter() - wall_start
        # No keys, no share of their time (and no time to divide by).
        if app_pid and run.keys and wall > 0:
            run.cpu_share = (cpu_seconds(app_pid) - cpu_start) / wall
        if args.burst:
            app.collect(args.idle_ms / 1000, 5)
            keys = bytes(TYPED[i % len(TYPED)] for i in range(args.burst))
            t0 = app.write(keys)
            chunks = app.collect(args.quiet_ms / 1000, 10, first=3, frame_end=app.sync)
            data = b"".join(c.data for c in chunks)
            ends = [chunks[index].ns for _, index in find_marks(chunks, SYNC_END)]
            run.burst = {
                "keys": args.burst,
                "quiet_us": round((chunks[-1].ns - t0) / 1000, 1) if chunks else None,
                "last_sync_us": round((ends[-1] - t0) / 1000, 1) if ends else None,
                "frames": data.count(SYNC_END),
                "bytes": len(data),
                "reads": len(chunks),
            }
        app.stop()
        if strace_log:
            run.strace = strace_writes(strace_log, marks)
        return run
    finally:
        if app is not None:
            app.close()
        if dump:
            dump.close()
        shutil.rmtree(home, ignore_errors=True)


def ms(stats: dict, key: str = "median") -> str:
    """Microseconds as milliseconds."""
    return f"{stats[key] / 1000:.2f}" if stats else "-"


def count(stats: dict, key: str = "median") -> str:
    return f"{stats[key]:.0f}" if stats else "-"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("binary", help="the matrix-rat to measure")
    parser.add_argument("--size", default="80x24", help="COLSxROWS (default 80x24)")
    parser.add_argument("--cell", default="9x18", help="cell size in pixels, WxH")
    parser.add_argument("--keys", type=int, default=200, help="keys typed one at a time")
    parser.add_argument("--runs", type=int, default=1, help="app starts (default 1)")
    parser.add_argument("--long", type=int, default=0,
                        help="characters pasted into the composer before measuring")
    parser.add_argument("--graphics", choices=["halfblocks", "kitty", "none"],
                        default="halfblocks",
                        help="answer the kitty graphics question (kitty), every question "
                        "but that one (halfblocks), or none (the app waits 1 s)")
    parser.add_argument("--room", help="press Ctrl-Down until this text is drawn, e.g. "
                        "palette.png for the demo's room with a picture")
    parser.add_argument("--room-tries", type=int, default=12)
    parser.add_argument("--burst", type=int, default=20,
                        help="keys written at once after the single keys (0: none)")
    parser.add_argument("--quiet-ms", type=float, default=20.0,
                        help="no output for this long ends a key's output")
    parser.add_argument("--pause-ms", type=float, default=30.0,
                        help="quiet required before each key")
    parser.add_argument("--jitter-ms", type=float, default=0.0,
                        help="a random pause of up to this long more before each key")
    parser.add_argument("--seed", type=int, default=1, help="of the random pauses")
    parser.add_argument("--idle-ms", type=float, default=500.0,
                        help="quiet that means the app is idle after start or a step")
    parser.add_argument("--label", default="")
    parser.add_argument("--json", help="append one JSON object per run to this file")
    parser.add_argument("--keys-json", help="append every key of every run to this file")
    parser.add_argument("--strace", action="store_true",
                        help="count the app's writes with strace (times not comparable)")
    parser.add_argument("--dump", help="write the app's raw output here (for debugging)")
    parser.add_argument("--show-key", type=int, metavar="N",
                        help="print the reads of the Nth key: times and escape sequences")
    args = parser.parse_args(argv)
    if args.strace and not shutil.which("strace"):
        parser.error("--strace needs strace on PATH")
    label = args.label or os.path.basename(args.binary)
    reports = []
    for n in range(args.runs):
        run = one_run(args, label)
        report = run.report()
        report.update(run=n + 1, size=args.size, long=args.long, graphics=args.graphics,
                      room=args.room or "")
        reports.append(report)
        if args.json:
            with open(args.json, "a", encoding="utf-8") as out:
                out.write(json.dumps(report) + "\n")
        if args.keys_json:
            with open(args.keys_json, "a", encoding="utf-8") as out:
                for k in run.keys:
                    out.write(json.dumps({"label": label, "run": n + 1, "size": args.size,
                                          "long": args.long, "graphics": args.graphics,
                                          "room": args.room or "", **k.__dict__}) + "\n")
        print(
            f"{label} run {n + 1}: {args.size} long={args.long} {args.graphics}"
            f" room={args.room or '-'} sync={'yes' if run.sync else 'no'}"
            f" | sync ms med {ms(report['sync_us'])} p95 {ms(report['sync_us'], 'p95')}"
            f" max {ms(report['sync_us'], 'max')}"
            f" | quiet ms med {ms(report['quiet_us'])} p95 {ms(report['quiet_us'], 'p95')}"
            f" max {ms(report['quiet_us'], 'max')}"
            f" | bytes med {count(report['bytes'])} reads med {count(report['reads'])}"
            f" split {report['split_frames']}/{len(run.keys)} cpu {report['cpu_share']}"
            f" unseen {report['unseen']}"
            f" | burst {run.burst}" + (f" | strace {run.strace}" if run.strace else ""),
            flush=True,
        )
    return 0


if __name__ == "__main__":
    sys.exit(main())
