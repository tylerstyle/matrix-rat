#!/usr/bin/env python3
"""A word that a browser check wants to be absent is a word that could be there (stdlib only):

    python3 -I -B web/tools/test_absent_words.py

`!note.includes("CANARY")` passes for ever once the word that is planted has got another name, or the
app says it in other words. So each such word has to stand somewhere else too: in the same file, in
the driver, or in the app. That is all this looks at. It does not see whether the word is planted
before the check, nor a word that is put together (`${name}`) or matched by a pattern.
"""

from __future__ import annotations

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CHECK = ROOT / "web" / "check"

# Said by neither the check nor the app, and yet it could come.
FROM_ELSEWHERE = {
    "closure invoked": "wasm-bindgen says it of a closure that is called too late",
}

WORD = r"""(?:"((?:\\.|[^"\\\n])+)"|'((?:\\.|[^'\\\n])+)'|`((?:\\.|[^`\\$\n])+)`)"""
CHAIN = r"!(?!=)\(?(?:await )?[\w$.?()\[\]]*?"
WANTS_ABSENT = re.compile(
    # !text.includes("word")
    rf"{CHAIN}\.includes\({WORD}\)"
    # !lines.some((l) => l.includes("word") || l.includes("other"))
    rf"|{CHAIN}\.some\(\(?\w+\)? => \w+\.includes\({WORD}\)(?: \|\| \w+\.includes\({WORD}\))*"
    # page.waitGone("word")
    rf"|\bwaitGone\({WORD}"
    # !/word|other/.test(text)
    r"|!/(?P<pattern>(?:\\.|[^/\\\n])+)/[a-z]*\.test\("
)
ASKED = re.compile(rf"(?:includes|waitGone)\({WORD}")
PLAIN = re.compile(r"(?:[^\\\[\](){}?*+^$.]|\\[./(){}\[\]?*+|^$-])+")
LETTERS = re.compile(r"[^\W\d_]{3}")


def unquoted(text: str) -> str:
    return re.sub(r"\\([\"'`./(){}\[\]?*+|^$-])", r"\1", text)


def code(text: str) -> str:
    """Without the lines that are comments; the others keep their numbers."""
    return re.sub(r"(?m)^[ \t]*//.*$", "", text)


def wanted_absent(text: str) -> tuple[list[tuple[int, str]], str]:
    """The words that a file wants to be absent, with their lines, and the file without these places."""
    words, rest, at = [], [], 0
    for place in WANTS_ABSENT.finditer(text):
        if place["pattern"]:
            found = [part for part in place["pattern"].split("|") if PLAIN.fullmatch(part)]
        else:
            found = [next(filter(None, groups)) for groups in ASKED.findall(place[0])]
        line = text.count("\n", 0, place.start()) + 1
        words += [(line, word) for word in map(unquoted, found) if LETTERS.search(word)]
        rest.append(text[at:place.start()])
        at = place.end()
    return words, unquoted("\n".join([*rest, text[at:]]))


def nowhere_else(files: dict[str, str], app: str) -> tuple[list[str], int]:
    """The words wanted absent that stand nowhere else, and how many were looked at."""
    looked = {name: wanted_absent(code(text)) for name, text in files.items()}
    driver = "\n".join(rest for name, (_, rest) in looked.items() if "/driver/" in name)
    faults, count = [], 0
    for name, (words, rest) in looked.items():
        for line, word in words:
            count += 1
            # The app's log puts its name before each line.
            said = word.removeprefix("matrix-rat: ")
            if word in rest or word in driver or said in app or word in FROM_ELSEWHERE:
                continue
            faults.append(f"{name}:{line}: {word!r} is wanted absent, and stands nowhere else")
    return faults, count


def the_checks() -> dict[str, str]:
    """Not the programs that measure (bench-*): there a `!` stands before what has to come."""
    files = [path for path in sorted(CHECK.rglob("*.mjs")) if not path.name.startswith("bench-")]
    return {path.relative_to(CHECK).as_posix(): path.read_text() for path in files}


def the_app() -> str:
    """What the app can say: its code, its pages, and the screens of its tests."""
    files = [ROOT / "web" / "index.html", *sorted((ROOT / "web").glob("*.js"))]
    for folder in (ROOT / "engine" / "src", ROOT / "web" / "src"):
        files += [path for path in sorted(folder.rglob("*")) if path.suffix in (".rs", ".snap")]
    # A long string of Rust's goes on in the next line.
    return re.sub(r"\\\n\s*", "", "\n".join(path.read_text() for path in files))


class AbsentWordsTests(unittest.TestCase):
    def test_every_word_wanted_absent_could_be_there(self) -> None:
        faults, count = nowhere_else(the_checks(), the_app())
        self.assertEqual(faults, [])
        self.assertGreater(count, 200, "the places are no longer found")

    def test_a_word_that_got_another_name_is_noticed(self) -> None:
        """What happened once: the word that is planted was renamed, the one looked for was not."""
        files = the_checks()
        name = "smoke/crash-safety.mjs"
        spoiled = files[name].replace('.stored.includes("CANARY_")', '.stored.includes("CANARY_H4")')
        self.assertNotEqual(spoiled, files[name])
        faults, _ = nowhere_else({**files, name: spoiled}, the_app())
        self.assertEqual(len(faults), 2, faults)
        self.assertTrue(all("'CANARY_H4'" in fault for fault in faults), faults)

    def test_each_way_to_want_a_word_absent_is_seen(self) -> None:
        for line in (
            'ok("it", !note.includes("gone"));',
            'ok("it", !(await page.text()).includes("gone"));',
            'ok("it", !lines.slice(3).some((l) => l.includes("there") || l.includes("gone")));',
            'await page.waitGone("gone", 5000);',
            "ok('it', !/there|gone/.test(note));",
        ):
            with self.subTest(line=line):
                faults, _ = nowhere_else({"smoke/a.mjs": f'type("there");\n{line}'}, "")
                self.assertEqual(faults, ["smoke/a.mjs:2: 'gone' is wanted absent, and stands nowhere else"])

    def test_a_word_that_stands_elsewhere_is_no_fault(self) -> None:
        wants = 'ok("it", !note.includes("secret"));'
        self.assertEqual(nowhere_else({"smoke/a.mjs": f'type("secret");\n{wants}'}, "")[0], [])
        self.assertEqual(nowhere_else({"smoke/a.mjs": wants}, 'log("secret")')[0], [])
        self.assertEqual(nowhere_else({"smoke/a.mjs": wants, "smoke/driver/b.mjs": 'type("secret");'}, "")[0], [])
        # Another part's word, or one in a comment, does not count.
        self.assertEqual(len(nowhere_else({"smoke/a.mjs": wants, "smoke/b.mjs": 'type("secret");'}, "")[0]), 1)
        self.assertEqual(len(nowhere_else({"smoke/a.mjs": f"// secret\n{wants}"}, "")[0]), 1)


if __name__ == "__main__":
    unittest.main()
