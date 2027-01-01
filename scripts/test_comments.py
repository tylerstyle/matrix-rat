#!/usr/bin/env python3
"""A comment says what it means, in words that somebody who comes new to the project can follow
(stdlib only):

    python3 -I -B scripts/test_comments.py
    python3 -I -B scripts/test_comments.py --list [folder or file…]    # where they are

It does not point to a number of some review or plan ("L1", "A4-1", "Nit 3", "Finding 2"): nobody
can look that up. What the number stood for is said, or left out. Nor does it say who found it. The same holds for the names of
the checks in web/check, which are all that is seen of a check that fails.

A point of a page in docs/ may be named together with the page ("docs/developers/X.md, B4"), and
a name that the code of the file has as well (outside its strings) means that.
"""

from __future__ import annotations

import os
import re
import subprocess
import sys
import unittest
from collections.abc import Iterator
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

SLASHES = (".rs", ".js", ".mjs", ".cjs", ".css")
HASHES = (".sh", ".py", ".nix", ".toml", ".yml", ".yaml")
PAGES = (".html",)
NOT_OURS = {".git", ".claude", ".agents", "target", "result", "vendor", "node_modules", "__pycache__"}
NOT_OURS |= {"work", "artifacts", "corpus", "coverage"}  # what fuzz/ is run with, and what that leaves
# Strings come first, so that "https://…" in one begins no comment.
RUST = re.compile(
    r"(?<!\w)b?r(?P<h>#*)\".*?\"(?P=h)|b?\"(?:\\.|[^\"\\])*\"|'(?:\\[^\n']+|[^\n'\\])'"
    r"|(?P<comment>//[^\n]*|/\*.*?\*/)",
    flags=re.S,
)
SCRIPT = re.compile(
    r"(?P<text>\"(?:\\.|[^\"\\\n])*\"|'(?:\\.|[^'\\\n])*'|`(?:\\.|[^`\\])*`)"
    r"|(?P<comment>(?<![:\\/])//[^\n]*|/\*.*?\*/)",
    flags=re.S,
)
HASH = re.compile(r"(?P<comment>(?:^|(?<=\s))#[^\n]*|\"\"\".*?\"\"\")", flags=re.M | re.S)

HTML = re.compile(r"(?P<comment><!--.*?-->)", flags=re.S)
STRING = re.compile(r"b?r(#*)\".*?\"\1|\"(?:\\.|[^\"\\])*\"|'(?:\\.|[^'\\\n])*'|`(?:\\.|[^`\\])*`", flags=re.S)

NUMBER = re.compile(
    r"(?<![\w#/.%\\&+-])(?:"
    r"(?:[A-Z]{1,2}\d?-)?[A-EG-Z]-?\d{1,2}(?:-\d{1,2})?(?:/[A-Z]\d{1,2}(?:-\d{1,2})?)*"
    r"|F\d{1,2}(?=:)"
    r"|(?:[Nn]it|[Ff]inding|[Ii]tem|[Rr]eview|[Rr]ound|Task) ?#?\d+[a-z]?|(?:[a-z]+-)?[Aa]gy|[a-z]+-claude"
    r")(?![\w-])"
)
"""Quicker to look for: a text that has none of these has no such number."""
MAYBE = re.compile(r"[A-Z]-?\d{1,2}(?!\w)|[NnFfIiRr](?:it|inding|tem|eview|ound) ?#?\d")
PAGE = re.compile(r"(docs/[\w./-]+\.md),? +(?:[a-z]+ )?([A-Z]\d{1,2})\b")
"""What looks like such a number and is the name of something, wherever it stands."""
NAMES = {"X11"}
"""The same, in the one file (or folder) that speaks of it."""
NAMES_IN: dict[str, set[str]] = {
    "engine/src/app/big_upload/behind/tests.rs": {"V0", "V1", "V3", "V4"},  # the videos of these tests
    "engine/src/matrix/source.rs": {"C1"},  # the control characters U+0080 to U+009F
    "engine/src/matrix/unwedge/tests/on_a_server.rs": {"R1", "R2"},  # two devices of the one who receives
    "engine/src/matrix/verify/own/secrets.rs": {"R1", "R2"},  # the first and the second request
    "engine/src/picture_metadata/kinds.rs": {"P1", "P6", "P7"},  # how these pictures begin
    "engine/src/upload/file_type.rs": {"P1"},  # how a PBM picture begins
    "scripts/test_comments.py": {"Finding 2", "Finding #2", "N5", "Round 6", "Item 2"},  # its own examples
    "web/check/bench-emoji.mjs": {"V8"},  # Chromium's JavaScript engine
    "web/check/smoke/encryption.mjs": {"R1", "R2"},  # the two browsers of the one who receives
    "web/tools/check_modules.mjs": {"V8"},  # Node's JavaScript engine
}


def maybe(text: str) -> bool:
    return any(word in text for word in ("agy", "Agy", "-claude", "Task")) or MAYBE.search(text) is not None


def parts(name: str, text: str) -> Iterator[re.Match[str]]:
    if name.endswith(".rs"):
        return RUST.finditer(text)
    if name.endswith(PAGES):
        return HTML.finditer(text)
    return (SCRIPT if name.endswith(SLASHES) else HASH).finditer(text)


def spoken(name: str, text: str) -> tuple[list[tuple[int, str]], str]:
    """What a file says to a reader, each with the line on which it begins, and the rest of it."""
    said, code, line, done = [], [], 1, 0
    checks = name.startswith("web/check/")
    for match in parts(name, text):
        part = match["comment"] or (match["text"] if checks and "text" in match.groupdict() else None)
        if part:
            code.append(text[done : match.start()])
            line += text.count("\n", done, match.start())
            said.append((line, part))
            line += part.count("\n")
            done = match.end()
    return said, "".join([*code, text[done:]])


def numbers(name: str, text: str) -> list[tuple[int, str]]:
    """The numbers of reviews in a file, each with its line."""
    if not maybe(text):
        return []
    said, code = spoken(name, text)
    known = NAMES.union(*(names for place, names in NAMES_IN.items() if name.startswith(place)))
    code = STRING.sub('""', code)
    found = []
    for line, part in said:
        if not maybe(part):
            continue
        pages = {point for page, point in PAGE.findall(part) if (ROOT / page).is_file()}
        for match in NUMBER.finditer(part):
            if match[0] in known | pages or re.search(rf"\b{re.escape(match[0])}\b", code):
                continue
            found.append((line + part.count("\n", 0, match.start()), match[0]))
    return found


def numbers_in(name: str) -> list[tuple[int, str]]:
    return numbers(name, (ROOT / name).read_text(encoding="utf-8"))


def all_numbers(places: tuple[str, ...] = ("",)) -> list[tuple[str, int, str]]:
    names = [name for name in files() if name.startswith(places)]
    with ProcessPoolExecutor(max_workers=8) as several:
        found = several.map(numbers_in, names, chunksize=32)
        return [(name, line, what) for name, some in zip(names, found) for line, what in some]


def listed() -> list[str]:
    """What git knows of; nothing in a copy without `.git`, as on a build machine."""
    git = ["git", "-C", str(ROOT), "ls-files", "-co", "--exclude-standard"]
    try:
        return subprocess.run(git, capture_output=True, text=True, check=False).stdout.split("\n")
    except OSError:
        return []


def walked() -> list[str]:
    """The same without git: every folder but those of builds and of the tools one works with."""
    found = []
    for folder, below, names in os.walk(ROOT):
        below[:] = [name for name in below if name not in NOT_OURS and not name.startswith("dist")]
        found += [(Path(folder) / name).relative_to(ROOT).as_posix() for name in names]
    return sorted(found)


def ours(names: list[str]) -> list[str]:
    kinds = SLASHES + HASHES + PAGES
    return [
        name
        for name in names
        if name.endswith(kinds) and "/vendor/" not in f"/{name}" and (ROOT / name).is_file()
    ]


def files() -> list[str]:
    return ours(listed()) or ours(walked())


class Comments(unittest.TestCase):
    def test_no_comment_points_to_a_number_of_a_review(self) -> None:
        self.assertGreater(len(files()), 1500, "the files are no longer found")
        found = [f"{name}:{line}: {what}" for name, line, what in all_numbers()]
        self.assertEqual(found, [], "say in words what it stands for, or leave it out")

    def test_the_same_files_are_found_without_git(self) -> None:
        self.assertGreater(len(ours(walked())), 1500)
        self.assertEqual(set(ours(listed())) - set(ours(walked())), set())

    def test_a_number_is_found_in_every_kind_of_comment(self) -> None:
        for name, text, found in [
            ("a.rs", "let a = 1; // as before (L1)\n", ["L1"]),
            ("a.rs", "/// One.\n/// Two (`A4-1`, `H3-2`).\nfn a() {}\n", ["A4-1", "H3-2"]),
            ("a.rs", "/* Nit 3: small */", ["Nit 3"]),
            ("a.mjs", "// Finding #2 & N5 / L1\n", ["Finding #2", "N5", "L1"]),
            ("a.rs", "// as agy found it (Task 211)\n", ["agy", "Task 211"]),
            ("a.rs", "// R2-L1 and R3-N2, Nit5\n", ["R2-L1", "R3-N2", "Nit5"]),
            ("a.rs", "// Agy saw it, matrix-agy, matrix-claude\n", ["Agy", "matrix-agy", "matrix-claude"]),
            ("a.rs", "// M-1 and Nit 9c\n// F16: as the others\n", ["M-1", "Nit 9c", "F16"]),
            ("a.rs", '// As L1 wants.\nassert!(a, "L1: closed");\n', ["L1"]),
            ("a.html", "<p>L1</p> <!-- as in N2 -->", ["N2"]),
            ("a.css", "a { color: red; /* M2 */ }", ["M2"]),
            ("a.sh", "true # Round 6 Item 2\n", ["Round 6", "Item 2"]),
            ("a.py", '"""What N4 wants."""\n', ["N4"]),
            ("web/check/a.mjs", 'ok("the picker closes (D5)", closed);', ["D5"]),
            ("web/check/a.mjs", "ok(`${kind}: closes (U-N2/R3-9)`, closed);", ["U-N2/R3-9"]),
        ]:
            with self.subTest(text):
                self.assertEqual([what for _, what in numbers(name, text)], found)

    def test_what_only_looks_like_one_is_left_alone(self) -> None:
        for name, text in [
            ("a.rs", 'let a = "L1"; let b = r#"// N2"#; let c = \'"\'; // plain\n'),
            ("a.rs", "// `F5` and X11, MSC4108, H264, UTF-8, #L10, v1.9, A4-sized, %C3%A9\n"),
            ("a.rs", "const R1: u8 = 1; // R1 is the first\n"),
            ("a.js", 'fetch("https://example.org/L1"); // plain\n'),
            ("web/src/a.js", 'say("L1");'),
            ("a.sh", 'echo "${a#L1}" a#L1\n'),
            ("a.rs", "// (docs/developers/WEB-PHASE-3.md, B4)\n"),
        ]:
            with self.subTest(text):
                self.assertEqual(numbers(name, text), [])

    def test_the_line_is_the_one_it_stands_on(self) -> None:
        text = "// one\nlet a = 1;\n/* two\n   L1 */ let b = 2; // N2\n"
        self.assertEqual(numbers("a.rs", text), [(4, "L1"), (4, "N2")])


def main() -> None:
    if sys.argv[1:2] != ["--list"]:
        unittest.main()
    found = all_numbers(tuple(sys.argv[2:]) or ("",))
    for name, line, what in found:
        said = (ROOT / name).read_text(encoding="utf-8").split("\n")[line - 1].strip()
        print(f"{name}:{line}: {what}: {said}")
    print(f"{len(found)} in all")


if __name__ == "__main__":
    main()
