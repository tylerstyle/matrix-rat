#!/usr/bin/env python3
"""Tests of fuzz/run.sh and fuzz/nightly.sh with stand-ins for cargo, rustc and the fuzz
targets (stdlib only, no Rust needed):

    python3 -I -B fuzz/test_run.py
"""

from __future__ import annotations

import importlib.util
import os
import shutil
import signal
import stat
import subprocess
import tempfile
import time
import unittest
import unittest.mock
from pathlib import Path

RUN_SH = Path(__file__).resolve().parent / "run.sh"
NIGHTLY_SH = RUN_SH.with_name("nightly.sh")
FLAGS = "--fuzz-dir fuzz --release --debug-assertions --sanitizer none"

# `cargo fuzz build|run` as run.sh calls it: each call is written down; a run copies its
# target's cases into the artifacts folder, as libFuzzer does, and ends with its status.
CARGO = r"""#!/bin/sh
printf '%s\n' "$*" >>"$STUB_CALLS"
[ "$1" = fuzz ] || exit 90
command=$2
shift 2
target=
while [ $# -gt 0 ]; do
  case "$1" in
    --fuzz-dir | --sanitizer) shift 2 ;;
    --) break ;;
    -*) shift ;;
    *) target=$1; break ;;
  esac
done
if [ "$command" = build ] && [ -n "${STUB_BUILD_HANGS:-}" ]; then
  echo $$ >"$STUB_BUILD_HANGS"
  exec sleep 60
fi
[ "$command" = build ] && exit "${STUB_BUILD:-0}"
[ "$command" = run ] || exit 91
scenario="$STUB_SCENARIOS/$target"
for case in "$scenario"/artifacts/*; do
  [ -f "$case" ] && cp "$case" "fuzz/artifacts/$target/"
done
echo "#64: cov: 1 ft: 1 corp: 1/1b exec/s: 0 rss: 1Mb"
if [ -f "$scenario/hangs" ]; then
  echo $$ >"$scenario/pid"
  exec sleep 60
fi
exit "$(cat "$scenario/status" 2>/dev/null || echo 0)"
"""

RUSTC = """#!/bin/sh
echo "host: stub-host"
"""

# A built fuzz target, given one case (the last argument): the case's first word says how
# it fails, `panic <file:line:column>`, `rule <its name>` (a panic at one place for all),
# `timeout`, or anything else for not at all.
TARGET = r"""#!/bin/sh
for input; do :; done
read -r kind place rest <"$input"
case "$kind" in
  panic) echo "thread '<unnamed>' panicked at /build/matrix-rat/$place:"; echo "the message"; exit 77 ;;
  rule) echo "finding: $place $rest"; echo "panicked at engine/src/one.rs:1:1:"; exit 77 ;;
  timeout) echo "==1== ERROR: libFuzzer: timeout after 2 seconds"; exit 70 ;;
  *) exit 0 ;;
esac
"""


def program(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    path.chmod(path.stat().st_mode | stat.S_IXUSR)


class RunScript(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        root = Path(self.tmp.name)
        self.repo = root / "repo"
        self.fuzz = self.repo / "fuzz"
        self.bin = root / "bin"
        self.scenarios = root / "scenarios"
        self.calls = root / "calls"
        (self.fuzz / "fuzz_targets").mkdir(parents=True)
        shutil.copy2(RUN_SH, self.fuzz / "run.sh")
        shutil.copy2(NIGHTLY_SH, self.fuzz / "nightly.sh")
        program(self.bin / "cargo", CARGO)
        program(self.bin / "cargo-fuzz", "#!/bin/sh\nexit 0\n")
        program(self.bin / "rustc", RUSTC)
        for target in ("alpha", "beta"):
            (self.fuzz / "fuzz_targets" / f"{target}.rs").write_text("")
            (self.fuzz / "corpus" / target).mkdir(parents=True)
            program(self.fuzz / "target" / "stub-host" / "release" / target, TARGET)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def scenario(self, target: str, status: int, **artifacts: str) -> None:
        folder = self.scenarios / target / "artifacts"
        folder.mkdir(parents=True)
        (self.scenarios / target / "status").write_text(f"{status}\n")
        for name, case in artifacts.items():
            (folder / name.replace("_", "-")).write_text(case + "\n")

    def environment(self) -> dict[str, str]:
        env = {
            key: value
            for key, value in os.environ.items()
            if key not in ("CARGO_TARGET_DIR", "BASHOPTS")
        }
        env["PATH"] = f"{self.bin}{os.pathsep}{env.get('PATH', '')}"
        env["STUB_CALLS"] = str(self.calls)
        env["STUB_SCENARIOS"] = str(self.scenarios)
        return env

    def run_script(
        self, *args: str, script: str = "run.sh", bashopts: str | None = None
    ) -> subprocess.CompletedProcess[str]:
        env = self.environment()
        if bashopts is not None:
            env["BASHOPTS"] = bashopts
        return subprocess.run(
            ["bash", str(self.fuzz / script), *args],
            capture_output=True,
            text=True,
            env=env,
            timeout=60,
            check=False,
        )

    def calls_made(self) -> list[str]:
        if not self.calls.exists():
            return []
        return self.calls.read_text().splitlines()

    def kept(self, target: str) -> list[str]:
        folder = self.fuzz / "regressions" / target
        return sorted(path.name for path in folder.iterdir()) if folder.exists() else []

    def test_a_run_that_ends_well_finds_nothing_new(self) -> None:
        done = self.run_script("alpha", "5")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("Nothing new found.", done.stdout)

    def test_a_run_that_fails_and_keeps_no_case_is_a_failed_run(self) -> None:
        self.scenario("alpha", 1)
        done = self.run_script("all", "5")
        self.assertEqual(done.returncode, 3, done.stdout)
        self.assertIn("alpha  (fuzz/work/alpha.log)", done.stderr)
        self.assertNotIn("beta  (", done.stderr)
        self.assertNotIn("Nothing new found.", done.stdout)

    def test_a_case_that_passes_when_run_again_does_not_explain_a_failed_run(self) -> None:
        self.scenario("alpha", 1, crash_1="pass")
        done = self.run_script("alpha", "5")
        self.assertEqual(done.returncode, 3, done.stdout)
        self.assertIn("alpha  (fuzz/work/alpha.log)", done.stderr)
        self.assertEqual(self.kept("alpha"), [])

    def test_a_case_left_by_an_earlier_run_does_not_explain_a_failed_run(self) -> None:
        old = self.fuzz / "artifacts" / "alpha" / "crash-old"
        old.parent.mkdir(parents=True)
        old.write_text("panic engine/src/old.rs:1:1\n")
        self.scenario("alpha", 1)
        done = self.run_script("alpha", "5")
        self.assertEqual(done.returncode, 3, done.stdout)
        self.assertFalse(old.exists())
        self.assertEqual(self.kept("alpha"), [])

    def test_a_new_fault_is_kept_once_by_its_smallest_case(self) -> None:
        self.scenario(
            "alpha",
            1,
            crash_a="panic engine/src/a.rs:1:5",
            crash_b="panic engine/src/a.rs:1:5 and a longer case",
            crash_c="panic engine/src/c.rs:3:9",
        )
        done = self.run_script("alpha", "5")
        self.assertEqual(done.returncode, 1, done.stderr)
        self.assertEqual(self.kept("alpha"), ["crash-a", "crash-c"])
        self.assertIn("fuzz/regressions/alpha/crash-a  (engine/src/a.rs:1:5)", done.stdout)
        self.assertNotIn("Nothing new found.", done.stdout)

    def test_what_a_target_calls_its_finding_tells_cases_apart(self) -> None:
        self.scenario(
            "alpha",
            1,
            crash_a="rule FocusShown, Settings",
            crash_b="rule FocusShown, Settings",
            crash_c="rule FocusShown, Keys",
        )
        done = self.run_script("alpha", "5", "--keep-going")
        self.assertEqual(done.returncode, 1, done.stderr)
        self.assertEqual(self.kept("alpha"), ["crash-a", "crash-c"])
        self.assertIn("crash-c  (FocusShown, Keys)", done.stdout)

    def test_a_fault_a_kept_case_shows_explains_the_failed_run_and_is_not_kept_again(self) -> None:
        known = self.fuzz / "regressions" / "alpha" / "known"
        known.parent.mkdir(parents=True)
        known.write_text("panic engine/src/k.rs:2:2\n")
        self.scenario("alpha", 1, crash_x="panic engine/src/k.rs:2:2 again")
        done = self.run_script("alpha", "5")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(self.kept("alpha"), ["known"])
        self.assertIn("stopped at a fault", done.stdout)
        self.assertIn("Nothing new found.", done.stdout)

    def test_a_timeout_is_kept_when_command_substitutions_inherit_errexit(self) -> None:
        self.scenario("alpha", 1, timeout_t="timeout")
        done = self.run_script("alpha", "5", bashopts="inherit_errexit")
        self.assertEqual(done.returncode, 1, done.stderr)
        self.assertIn("fuzz/regressions/alpha/timeout-t  (a timeout)", done.stdout)
        self.assertEqual(self.kept("alpha"), ["timeout-t"])

    def test_no_seconds_or_zero_seconds_is_refused_before_anything_is_built(self) -> None:
        for seconds in ("0", "00", "07", "", "x", "-1"):
            with self.subTest(seconds=seconds):
                done = self.run_script("alpha", seconds)
                self.assertEqual(done.returncode, 2, done.stdout)
                self.assertIn("usage:", done.stderr)
        self.assertEqual(self.calls_made(), [])

    def test_one_target_is_built_alone_and_all_builds_every_target(self) -> None:
        self.run_script("beta", "5")
        self.assertEqual(self.calls_made()[0], f"fuzz build {FLAGS} beta")
        self.calls.unlink()
        self.run_script("all", "5")
        calls = self.calls_made()
        self.assertEqual(calls[0], f"fuzz build {FLAGS}")
        self.assertEqual(
            [call.split(" -- ")[0] for call in calls[1:]],
            [
                f"fuzz run {FLAGS} alpha fuzz/work/alpha fuzz/corpus/alpha",
                f"fuzz run {FLAGS} beta fuzz/work/beta fuzz/corpus/beta",
            ],
        )

    def test_a_build_alone_runs_no_target(self) -> None:
        done = self.run_script("--build")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(self.calls_made(), [f"fuzz build {FLAGS}"])
        self.assertEqual(self.run_script("--build", "5").returncode, 2)

    def nightly(self, *args: str) -> subprocess.CompletedProcess[str]:
        return self.run_script(*args, script="nightly.sh")

    def seconds_given(self) -> list[str]:
        """The time each run was given, by the calls written down."""
        return [
            word.removeprefix("-max_total_time=")
            for call in self.calls_made()
            for word in call.split()
            if word.startswith("-max_total_time=")
        ]

    def test_a_quiet_night_runs_every_target_and_ends_with_zero(self) -> None:
        done = self.nightly("60", "2")
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        self.assertIn("2 targets, 2 at once, 60 s each", done.stdout)
        self.assertIn("nothing new found.", done.stdout)
        for target in ("alpha", "beta"):
            self.assertRegex(done.stdout, rf"{target} +64 runs  nothing new")
        # Built once for all, first.
        self.assertEqual(self.calls_made()[0], f"fuzz build {FLAGS}")

    def test_targets_that_take_turns_share_the_time(self) -> None:
        done = self.nightly("61", "1")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(self.seconds_given(), ["30", "30"])

    def test_no_more_run_at_once_than_there_are_targets(self) -> None:
        done = self.nightly("60", "9")
        self.assertIn("2 targets, 2 at once, 60 s each", done.stdout)
        self.assertEqual(self.seconds_given(), ["60", "60"])

    def test_without_a_number_as_many_run_as_there_are_cores_to_spare(self) -> None:
        program(self.bin / "nproc", "#!/bin/sh\necho 1\n")
        done = self.nightly("60")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("2 targets, 1 at once, 30 s each", done.stdout)

    def test_a_night_lists_what_is_new_and_ends_with_one(self) -> None:
        self.scenario(
            "beta",
            1,
            crash_a="panic engine/src/a.rs:1:5",
            crash_b="panic engine/src/b.rs:2:7 and more",
        )
        done = self.nightly("60", "2")
        self.assertEqual(done.returncode, 1, done.stdout + done.stderr)
        self.assertEqual(self.kept("beta"), ["crash-a", "crash-b"])
        self.assertRegex(done.stdout, r"alpha +64 runs  nothing new")
        self.assertRegex(done.stdout, r"beta +64 runs  2 NEW")
        self.assertIn("2 new findings, 0 failed runs", done.stdout)
        self.assertIn("fuzz/regressions/beta/crash-a  (engine/src/a.rs:1:5)", done.stdout)
        self.assertNotIn("quiet night", done.stdout)

    def test_a_night_with_a_failed_run_ends_with_three_and_still_lists_the_rest(self) -> None:
        self.scenario("alpha", 1)
        self.scenario("beta", 1, crash_a="panic engine/src/a.rs:1:5")
        done = self.nightly("60", "1")
        self.assertEqual(done.returncode, 3, done.stdout + done.stderr)
        self.assertRegex(done.stdout, r"alpha .*FAILED: see fuzz/work/alpha.log")
        self.assertIn("1 new findings, 1 failed runs", done.stdout)
        self.assertIn("fuzz/regressions/beta/crash-a", done.stdout)

    def test_a_night_whose_build_fails_runs_nothing_and_ends_with_three(self) -> None:
        with unittest.mock.patch.dict(os.environ, STUB_BUILD="101"):
            done = self.nightly("60", "2")
        self.assertEqual(done.returncode, 3, done.stdout)
        self.assertIn("could not be built", done.stderr)
        self.assertEqual(self.calls_made(), [f"fuzz build {FLAGS}"])

    def test_a_night_without_a_time_or_with_too_little_is_refused_before_a_build(self) -> None:
        for args in ((), ("0",), ("x",), ("60", "0"), ("60", "2", "3"), ("1", "1")):
            with self.subTest(args=args):
                self.assertEqual(self.nightly(*args).returncode, 2)
        self.assertEqual(self.calls_made(), [])

    def stopped_night(self, pid_file: Path, sent: signal.Signals) -> int:
        """Sends the signal to a night as soon as what hangs under it has written down its
        pid, and gives the night's exit status once that is gone."""
        night = subprocess.Popen(
            ["bash", str(self.fuzz / "nightly.sh"), "60", "2"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            env=self.environment(),
        )
        try:
            for _ in range(200):
                if pid_file.exists() and pid_file.read_text().strip():
                    break
                time.sleep(0.05)
            hanging = int(pid_file.read_text())
            night.send_signal(sent)
            status = night.wait(timeout=20)
        finally:
            night.kill()
            night.wait()
        for _ in range(100):
            if not self.runs(hanging):
                break
            time.sleep(0.05)
        self.assertFalse(self.runs(hanging), "it still runs")
        return status

    @staticmethod
    def runs(pid: int) -> bool:
        """Whether the process still runs. One that has ended keeps its entry in /proc until
        its parent asks for it, and the first process of a container may never do so."""
        try:
            status = Path(f"/proc/{pid}/stat").read_text()
        except (FileNotFoundError, ProcessLookupError):
            return False
        # "123 (name, which may hold anything) S ..."
        return status.rpartition(")")[2].split()[0] not in ("Z", "X")

    def test_a_night_that_is_stopped_stops_its_fuzzers(self) -> None:
        self.scenario("alpha", 0)
        (self.scenarios / "alpha" / "hangs").write_text("")
        pid_file = self.scenarios / "alpha" / "pid"
        self.assertEqual(self.stopped_night(pid_file, signal.SIGTERM), 143)

    def test_a_night_that_is_stopped_while_it_builds_stops_the_build(self) -> None:
        self.scenario("alpha", 0)
        for sent, status in ((signal.SIGTERM, 143), (signal.SIGINT, 130)):
            with self.subTest(sent=sent):
                pid_file = self.scenarios / f"build-{status}"
                with unittest.mock.patch.dict(os.environ, STUB_BUILD_HANGS=str(pid_file)):
                    self.assertEqual(self.stopped_night(pid_file, sent), status)
        self.assertEqual(self.calls_made(), [f"fuzz build {FLAGS}"] * 2)


class AnimationSeeds(unittest.TestCase):
    def test_the_seeds_are_what_their_script_makes(self) -> None:
        here = Path(__file__).resolve().parent
        spec = importlib.util.spec_from_file_location("animation_seeds", here / "animation_seeds.py")
        made = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(made)
        folder = here / "corpus" / "animation"
        kept = {path.name: path.read_bytes() for path in folder.iterdir()}
        self.assertEqual(made.seeds(), kept)


if __name__ == "__main__":
    unittest.main()
