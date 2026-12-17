#!/usr/bin/env python3
"""Tests of scripts/typing-latency.py against a stand-in for the app (stdlib only, no Rust
needed): a small program in the pty that asks the terminal questions, as the app does,
and draws a frame for every key, with or without synchronized updates.

    python3 -I -B scripts/test_typing_latency.py
"""

from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

HARNESS = Path(__file__).resolve().parent / "typing-latency.py"
spec = importlib.util.spec_from_file_location("typing_latency", HARNESS)
assert spec and spec.loader
harness = importlib.util.module_from_spec(spec)
# Registered before it runs: its dataclasses look their module up by name.
sys.modules["typing_latency"] = harness
spec.loader.exec_module(harness)

# MODE: "sync" (a frame in one write, wrapped in CSI ? 2026 h/l), "split" (its end in a
# second write 5 ms later, as 1.7.0 flushes), "cut" (both markers cut in two by a write
# boundary, the end's second half 50 ms later), "plain" (no synchronized updates, as 1.6.2).
# COALESCE: one frame for every key that arrived together, or one per key.
FAKE_APP = r"""
import os, re, select, signal, sys, termios, time, tty
MODE = "@MODE@"
COALESCE = @COALESCE@
signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
tty.setraw(0)
os.write(1, b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[?u\x1b[16t\x1b[c")
reply = b""
deadline = time.monotonic() + 1
while not re.search(rb"\x1b\[\?[0-9;]*c", reply) and time.monotonic() < deadline:
    if select.select([0], [], [], 0.05)[0]:
        reply += os.read(0, 1024)

def frame(cells):
    if MODE == "plain":
        os.write(1, cells)
    elif MODE == "split":
        os.write(1, b"\x1b[?2026h" + cells)
        time.sleep(0.005)
        os.write(1, b"\x1b[?2026l")
    elif MODE == "cut":
        os.write(1, b"\x1b[?20")
        time.sleep(0.005)
        os.write(1, b"26h" + cells + b"\x1b[?20")
        time.sleep(0.05)
        os.write(1, b"26l")
    else:
        os.write(1, b"\x1b[?2026h" + cells + b"\x1b[?2026l")

frame((b"KITTY " if b"\x1b_Gi=31;OK\x1b\\" in reply else b"HALF ") + b"." * 2000)
while True:
    select.select([0], [], [])
    data = os.read(0, 1024)
    if not data:
        break
    if COALESCE:
        frame(b"\x1b[1;1H" + data)
    else:
        for byte in data:
            frame(b"\x1b[1;1H" + bytes([byte]))
"""


class Harness(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.tmp = Path(self.dir.name)

    def tearDown(self):
        self.dir.cleanup()

    def fake(self, mode: str, coalesce: bool = True) -> str:
        app = self.tmp / f"fake-{mode}-{coalesce}"
        body = FAKE_APP.replace("@MODE@", mode).replace("@COALESCE@", str(coalesce))
        app.write_text(f"#!{sys.executable}\n{body}")
        app.chmod(0o755)
        return str(app)

    def measure(self, app: str, *extra: str) -> dict:
        out = self.tmp / "runs.json"
        dump = self.tmp / "dump"
        with contextlib.redirect_stdout(io.StringIO()):
            harness.main([app, "--keys", "6", "--burst", "4", "--pause-ms", "5",
                          "--quiet-ms", "30", "--idle-ms", "150", "--json", str(out),
                          "--dump", str(dump), *extra])
        lines = out.read_text().splitlines()
        self.assertEqual(len(lines), 1)
        report = json.loads(lines[0])
        report["dump"] = dump.read_bytes()
        return report

    def test_a_frame_in_one_write_ends_at_its_synchronized_update(self):
        report = self.measure(self.fake("sync"))
        self.assertTrue(report["sync"])
        self.assertEqual(report["keys"], 6)
        self.assertEqual(report["unseen"], 0)
        self.assertEqual(report["sync_us"]["n"], 6)
        self.assertEqual(report["frames"]["median"], 1)
        self.assertEqual(report["split_frames"], 0)
        # Both ways of finding the end agree on a frame that comes in one read.
        self.assertAlmostEqual(report["sync_us"]["median"], report["quiet_us"]["median"],
                               delta=1000)

    def test_a_frame_whose_end_comes_in_a_second_write_is_counted_as_split(self):
        report = self.measure(self.fake("split"))
        self.assertEqual(report["split_frames"], 6)
        self.assertGreaterEqual(report["tail_gap_us"]["median"], 4000)
        self.assertGreaterEqual(report["sync_us"]["median"], 5000)
        self.assertGreaterEqual(report["reads"]["median"], 2)

    def test_markers_cut_by_a_read_boundary_are_still_found(self):
        report = self.measure(self.fake("cut"))
        self.assertTrue(report["sync"])
        self.assertEqual(report["sync_us"]["n"], 6)
        self.assertEqual(report["split_frames"], 6)
        self.assertGreaterEqual(report["sync_us"]["median"], 50000)
        self.assertEqual(report["unseen"], 0)
        self.assertGreaterEqual(report["burst"]["last_sync_us"], 50000)

    def test_without_synchronized_updates_only_the_quiet_end_is_reported(self):
        report = self.measure(self.fake("plain"))
        self.assertFalse(report["sync"])
        self.assertEqual(report["sync_us"], {})
        self.assertEqual(report["quiet_us"]["n"], 6)
        self.assertEqual(report["unseen"], 0)

    def test_a_burst_drawn_in_one_frame_counts_one_frame(self):
        report = self.measure(self.fake("sync", coalesce=True))
        self.assertEqual(report["burst"]["frames"], 1)
        self.assertEqual(report["burst"]["keys"], 4)

    def test_a_burst_drawn_key_by_key_counts_a_frame_per_key(self):
        report = self.measure(self.fake("sync", coalesce=False))
        self.assertEqual(report["burst"]["frames"], 4)

    def test_random_pauses_before_keys_still_time_every_key(self):
        report = self.measure(self.fake("sync"), "--jitter-ms", "20")
        self.assertEqual(report["sync_us"]["n"], 6)
        self.assertEqual(report["unseen"], 0)

    def test_the_kitty_question_is_answered_only_when_asked_for(self):
        kitty = self.measure(self.fake("sync"), "--graphics", "kitty")
        self.assertIn(b"KITTY ", kitty["dump"])
        self.assertIn("graphics", kitty["asked"])
        half = self.measure_again(self.fake("sync"), "--graphics", "halfblocks")
        self.assertIn(b"HALF ", half["dump"])

    def test_no_keys_report_no_share_of_their_time(self):
        report = self.measure(self.fake("sync"), "--keys", "0")
        self.assertEqual(report["keys"], 0)
        self.assertIsNone(report["cpu_share"])

    def test_a_run_that_cannot_start_leaves_no_folder_and_no_open_file(self):
        temp = self.tmp / "temp"
        temp.mkdir()
        dump = self.tmp / "dump"
        before = sorted(os.listdir("/proc/self/fd"))
        saved, tempfile.tempdir = tempfile.tempdir, str(temp)
        try:
            with self.assertRaises(OSError):
                harness.main([str(self.tmp / "no-such-app"), "--dump", str(dump)])
        finally:
            tempfile.tempdir = saved
        self.assertEqual(list(temp.iterdir()), [])
        self.assertEqual(sorted(os.listdir("/proc/self/fd")), before)

    def measure_again(self, app: str, *extra: str) -> dict:
        (self.tmp / "runs.json").unlink()
        return self.measure(app, *extra)


def chunks(*parts: tuple[int, bytes]) -> list:
    return [harness.Chunk(ns, data) for ns, data in parts]


class AnalyseKey(unittest.TestCase):
    def test_a_letter_inside_an_escape_sequence_is_not_the_key_shown(self):
        frame = chunks((1000, b"\x1b[?2026h\x1b[0m\x1b[?2026l"))
        for char in (b"h", b"l", b"m"):
            with self.subTest(char=char):
                self.assertFalse(harness.analyse_key(0, frame, char, 0.0).seen)

    def test_the_frame_timed_is_the_one_that_shows_the_key(self):
        key = harness.analyse_key(0, chunks(
            (1000, b"\x1b[?2026h\x1b[0m\x1b[?2026l"),
            (5000, b"\x1b[?2026h\x1b[1;1Hm\x1b[?2026l")), b"m", 0.0)
        self.assertTrue(key.seen)
        self.assertEqual(key.sync_us, 5.0)
        self.assertEqual(key.frames, 2)

    def test_an_end_cut_by_a_read_boundary_ends_the_frame_in_the_later_read(self):
        key = harness.analyse_key(0, chunks(
            (1000, b"\x1b[?2026hx\x1b[?20"), (4000, b"26l")), b"x", 0.0)
        self.assertEqual(key.sync_us, 4.0)
        self.assertEqual(key.frames, 1)
        self.assertTrue(key.split)
        self.assertEqual(key.tail_gap_us, 3.0)

    def test_a_beginning_cut_by_a_read_boundary_still_opens_the_frame(self):
        key = harness.analyse_key(0, chunks(
            (1000, b"\x1b[?20"), (2000, b"26hx\x1b[?2026l")), b"x", 0.0)
        self.assertEqual(key.sync_us, 2.0)
        self.assertFalse(key.split)


class Answers(unittest.TestCase):
    def test_a_question_split_over_two_reads_is_answered_once_and_in_order(self):
        answers = harness.Answers("kitty", (9, 18))
        query = (b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\"
                 b"\x1b_Gi=32,s=1,v=1,a=q,t=d,f=24,o=z;eJxjYGAAAAADAAE=\x1b\\"
                 b"\x1b[?u\x1b[16t\x1b]11;?\x1b\\\x1b[c")
        first = answers.feed(query[:40])
        second = answers.feed(query[40:])
        third = answers.feed(b"more output")
        reply = first + second + third
        self.assertEqual(reply.count(b";OK\x1b\\"), 2)
        self.assertIn(b"\x1b_Gi=32;OK\x1b\\", reply)
        self.assertIn(b"\x1b[6;18;9t", reply)
        self.assertTrue(reply.endswith(b"\x1b[?62;22c"))
        self.assertEqual(answers.asked,
                         ["graphics", "graphics", "keyboard", "cell", "background",
                          "attributes"])

    def test_half_blocks_leave_the_graphics_question_unanswered(self):
        answers = harness.Answers("halfblocks", (9, 18))
        reply = answers.feed(b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c")
        self.assertNotIn(b"OK", reply)
        self.assertEqual(reply, b"\x1b[?62;22c")

    def test_no_answers_leave_every_question_open(self):
        answers = harness.Answers("none", (9, 18))
        self.assertEqual(answers.feed(b"\x1b[?u\x1b[16t\x1b[c"), b"")


class Spell(unittest.TestCase):
    def test_escape_sequences_are_spelled_out_and_text_only_counted(self):
        frame = (b"\x1b[?2026h\x1b[12;5H\x1b[38;2;1;2;3mab\x1b[0m\x1b[?25h\x1b]0;title\x07"
                 b"\x1b_Ga=T,q=2;AAAA\x1b\\\r\x1b[?2026l")
        self.assertEqual(
            harness.spell(frame),
            "CSI ?2026h CSI 12;5H CSI 38;2;1;2;3m <text 2> CSI 0m CSI ?25h OSC 0;… "
            "APC G<17 bytes> ^M CSI ?2026l")

    def test_repeated_sequences_are_counted_once(self):
        self.assertEqual(harness.spell(b"\x1b[Cx\x1b[Cx\x1b[C\x1b[C"),
                         "CSI C <text 1> CSI C <text 1> CSI C x2")


class Strace(unittest.TestCase):
    def test_writes_to_the_terminal_are_counted_per_key(self):
        with tempfile.NamedTemporaryFile("w", suffix=".log", delete=False) as log:
            log.write('7 100.000100 write(1, "\\33[?2026h"..., 900) = 900\n'
                      '7 100.000300 write(1, "\\33[?2026l", 8) = 8\n'
                      '8 100.000400 write(5, "x", 1) = 1\n'
                      '7 100.100100 write(1, "\\33[?2026hx\\33[?2026l", 20) = 20\n')
        try:
            counts = harness.strace_writes(log.name, [(100.0, 100.05), (100.1, 100.15)])
        finally:
            os.unlink(log.name)
        self.assertEqual(counts["keys_with_two_writes"], 1)
        self.assertEqual(counts["keys_with_one_write"], 1)
        self.assertAlmostEqual(counts["first_to_last_write_us"]["median"], 200, delta=1)


if __name__ == "__main__":
    unittest.main()
