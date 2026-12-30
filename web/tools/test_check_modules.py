#!/usr/bin/env python3
"""The browser checks (web/check/**/*.mjs) would start: check_modules.mjs finds no fault in them, and
it does find each kind of fault in a copy that was spoiled (stdlib and Node only):

    python3 -I -B web/tools/test_check_modules.py

Without this a wrong name in one of them would come out only in a run, after the page was built.
"""

from __future__ import annotations

import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

TOOLS = Path(__file__).resolve().parent
CHECK = TOOLS.parent / "check"

# A folder like web/check, small enough to spoil: a script, what it imports, and what they share.
SOUND = {
    "run.mjs": 'import { one } from "./parts/one.mjs";\nimport { start } from "./parts/driver/start.mjs";\nawait start();\nawait one();\n',
    "parts/one.mjs": 'import { readFileSync } from "node:fs";\nimport {\n  GRID, said as words,\n} from "./driver/start.mjs";\n'
    'export async function one() {\n  words(readFileSync(GRID, "utf8"));\n}\n',
    "parts/driver/start.mjs": 'export const GRID = "grid";\nexport async function start() {\n  await fetch("http://127.0.0.1:1/");\n}\n'
    'export function said(text) {\n  console.log(text);\n}\n',
}


class CheckModulesTests(unittest.TestCase):
    def _look(self, folder: Path) -> tuple[int, list[str]]:
        node = shutil.which("node")
        self.assertIsNotNone(node, "node must be on PATH")
        done = subprocess.run(
            [node, "--experimental-vm-modules", "--no-warnings", str(TOOLS / "check_modules.mjs"), str(folder)],
            capture_output=True, text=True, check=False, timeout=60,
        )
        self.assertEqual(done.stderr, "")
        *faults, _count = done.stdout.splitlines()
        return done.returncode, faults

    def _spoiled(self, file: str, old: str, new: str) -> list[str]:
        """The faults found when `old` is `new` in `file` of the sound folder."""
        with tempfile.TemporaryDirectory() as td:
            for name, text in SOUND.items():
                path = Path(td) / name
                path.parent.mkdir(parents=True, exist_ok=True)
                if name == file:
                    self.assertEqual(text.count(old), 1, f"{old!r} in {name}")
                    text = text.replace(old, new)
                path.write_text(text, encoding="utf-8")
            code, faults = self._look(Path(td))
            self.assertEqual(code, 1 if faults else 0)
            return faults

    def test_the_browser_checks_would_start(self) -> None:
        code, faults = self._look(CHECK)
        self.assertEqual((code, faults), (0, []))

    def test_a_sound_folder_has_no_fault(self) -> None:
        self.assertEqual(self._spoiled("run.mjs", "await one();", "await one();"), [])

    def test_a_mistake_in_the_syntax_is_found_with_its_line(self) -> None:
        faults = self._spoiled("parts/one.mjs", 'GRID, "utf8"));', 'GRID, "utf8");')
        self.assertEqual(len(faults), 1, faults)
        self.assertTrue(faults[0].startswith("parts/one.mjs:6: "), faults)

    def test_a_name_that_the_other_file_does_not_export_is_found(self) -> None:
        # The importer has it wrong, or the export is gone.
        for file, old, new in (
            ("parts/one.mjs", "GRID, said as words", "GRID, say as words"),
            ("parts/driver/start.mjs", "export function said", "function said"),
        ):
            faults = self._spoiled(file, old, new)
            self.assertEqual(len(faults), 1, faults)
            self.assertIn("parts/one.mjs: ", faults[0])
            self.assertIn("does not provide an export named", faults[0])

    def test_a_name_that_node_does_not_have_is_found(self) -> None:
        faults = self._spoiled("parts/one.mjs", "{ readFileSync }", "{ readFileSoon as readFileSync }")
        self.assertIn("parts/one.mjs: ", faults[0])
        self.assertIn("'readFileSoon'", faults[0])

    def test_a_file_that_is_not_there_is_found(self) -> None:
        self.assertEqual(
            self._spoiled("run.mjs", '"./parts/one.mjs"', '"./one.mjs"'),
            ['run.mjs imports "./one.mjs": there is no such file'],
        )

    def test_a_package_is_refused(self) -> None:
        self.assertEqual(
            self._spoiled("run.mjs", "await start();", 'import "playwright";\nawait start();'),
            ['run.mjs imports "playwright": no packages here'],
        )

    def test_a_name_that_is_not_used_is_found(self) -> None:
        # A comment that names it is no use of it.
        faults = self._spoiled("parts/one.mjs", 'words(readFileSync(GRID, "utf8"))', '// GRID is not read.\n  words(readFileSync("", "utf8"))')
        self.assertEqual(faults, ["parts/one.mjs imports GRID and does not use it"])

    def test_an_export_and_a_file_that_nobody_imports_are_found(self) -> None:
        faults = self._spoiled("parts/driver/start.mjs", 'export const GRID = "grid";', 'export const GRID = "grid";\nexport const LEFT = 1;')
        self.assertEqual(faults, ["parts/driver/start.mjs exports LEFT, which nobody imports"])
        faults = self._spoiled("run.mjs", 'import { one } from "./parts/one.mjs";', "const one = () => {};")
        self.assertIn("parts/one.mjs is imported by nobody", faults)

    def test_work_that_begins_with_the_import_is_found(self) -> None:
        for line, what in (
            ('await fetch("http://127.0.0.1:1/");', "fetch"),
            ("said(1);", "console.log"),
            ("setTimeout(start, 1);", "setTimeout"),
            ('import { rmSync } from "node:fs";\nrmSync("x");', "rmSync of node:fs"),
        ):
            faults = self._spoiled("parts/driver/start.mjs", 'export const GRID = "grid";', f'export const GRID = "grid";\n{line}')
            self.assertEqual(len(faults), 1, faults)
            self.assertIn("parts/driver/start.mjs:", faults[0])
            self.assertIn(f"does something when it is imported ({what})", faults[0])


if __name__ == "__main__":
    unittest.main()
