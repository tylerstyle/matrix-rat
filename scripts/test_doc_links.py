#!/usr/bin/env python3
"""Every relative link in the Markdown files of the repository leads somewhere: the file is
there, and it has the heading that the link names (stdlib only):

    python3 -I -B scripts/test_doc_links.py

The notes of a release are also read on the release's own page, where a relative link leads
nowhere. So those of the next one, which lie in docs/ until it is out, have none.

Where the pages for developers say "`name` in `file`", that file defines the name: somebody who
follows such a line looks for it there.
"""

from __future__ import annotations

import re
import subprocess
import sys
import unittest
from pathlib import Path
from urllib.parse import unquote

ROOT = Path(__file__).resolve().parent.parent
TEXT = r"!?\[(?:[^\[\]]|\[[^\[\]]*\])*\]"
ADDRESS = r"<?([^()\s<>]+(?:\([^()\s]*\)[^()\s]*)?)>?"
LINK = re.compile(TEXT + r"\(\s*" + ADDRESS + r"(?:\s+\"[^\"]*\")?\s*\)")
BLOCK = re.compile(r"^( {0,3})(```+|~~~+).*?^ {0,3}\2[`~]*[ \t]*$", flags=re.M | re.S)
SCHEME = re.compile(r"[a-z][a-z0-9+.-]*:")
NAMED = re.compile(r"`(?:\w+::)*(\w+)(?:\(\))?` in\s+`([\w./-]+\.(?:rs|mjs|js|py|sh))`")
DEFINES = r"\b(?:fn|struct|enum|trait|type|const|static|mod|macro_rules!|function|class|def|let) +"


def read(page: Path) -> str:
    return page.read_text(encoding="utf-8")


def without_code(text: str) -> str:
    return re.sub(r"(`+)(?!`).+?(?<!`)\1(?!`)", "", BLOCK.sub("", text), flags=re.S)


def links(text: str) -> list[str]:
    return [link for link in LINK.findall(without_code(text)) if not SCHEME.match(link)]


def anchors(text: str) -> set[str]:
    """The names of the headings, as GitHub and Forgejo make them."""
    found: set[str] = set()
    text = BLOCK.sub("", text)
    for heading in re.findall(r"^#{1,6} +(.+?) *#*$", text, flags=re.M):
        heading = re.sub(r"\[([^\]]*)\]\([^)]*\)", r"\1", heading)
        name = re.sub(r"[^\w\- ]", "", heading.lower()).replace(" ", "-")
        again, number = name, 0
        while again in found:
            number += 1
            again = f"{name}-{number}"
        found.add(again)
    return found | set(re.findall(r"<a (?:id|name)=\"([^\"]+)\"", text))


def broken(page: Path, text: str) -> list[str]:
    wrong = []
    for link in links(text):
        path, _, anchor = unquote(link).partition("#")
        target = page if not path else ROOT / path[1:] if path.startswith("/") else page.parent / path
        if not target.exists():
            wrong.append(f"{link}: no such file")
        elif anchor and target.suffix == ".md" and anchor not in anchors(read(target)):
            wrong.append(f"{link}: no such heading")
    return wrong


def not_there(text: str) -> list[str]:
    """What of "`name` in `file`" is not so. The file is named from the root, or from the folder
    of the sources that the page speaks of."""
    wrong = []
    for name, file in NAMED.findall(BLOCK.sub("", text)):
        folders = ["", "engine/src", "engine/src/matrix", "web/src", "web/check"]
        found = [ROOT / folder / file for folder in folders if (ROOT / folder / file).is_file()]
        if not found:
            wrong.append(f"{file}: no such file")
        elif not any(re.search(rf"{DEFINES}{name}\b", read(place)) for place in found):
            wrong.append(f"{name}: not in {file}")
    return wrong


def pages() -> list[Path]:
    git = ["git", "-C", str(ROOT), "ls-files", "*.md"]
    listed = subprocess.run(git, capture_output=True, text=True, check=False).stdout.split("\n")
    found = [ROOT / name for name in listed if name]
    # (An unpacked archive has no list.)
    others = [ROOT / "web/AGENTS.md", ROOT / "fuzz/README.md"]
    found = found or [*ROOT.glob("*.md"), *(ROOT / "docs").rglob("*.md"), *others]
    return [page for page in found if "vendor" not in page.parts and page.exists()]


class DocLinks(unittest.TestCase):
    def test_every_relative_link_leads_somewhere(self):
        found = pages()
        self.assertGreater(len(found), 20)
        self.assertGreater(sum(len(links(read(page))) for page in found), 100)
        wrong = [
            f"{page.relative_to(ROOT)}: {what}" for page in found for what in broken(page, read(page))
        ]
        self.assertEqual(wrong, [], "\n".join(wrong))

    def test_the_notes_of_the_next_release_have_no_relative_link(self):
        notes = ROOT.glob("docs/RELEASE-NOTES-*.md")
        wrong = [f"{page.name}: {link}" for page in notes for link in links(read(page))]
        self.assertEqual(wrong, [], "write docs/PAGE.md as plain words, or the whole address")

    def test_what_is_said_to_be_in_a_file_is_there(self):
        found = [page for page in pages() if page.name == "AGENTS.md" or "developers" in page.parts]
        # (These two tell what was, on a day, and not where it is now.)
        found = [page for page in found if page.name not in ("REVIEW-LOG.md", "DECISIONS.md")]
        self.assertGreater(sum(len(NAMED.findall(read(page))) for page in found), 30)
        wrong = [f"{page.relative_to(ROOT)}: {what}" for page in found for what in not_there(read(page))]
        self.assertEqual(wrong, [], "\n".join(wrong))

    def test_a_name_that_is_elsewhere_is_found(self):
        there = "`home` in `matrix/home.rs`, `Changes` in `identity.rs`, `App::in_thread` in\n`app/thread.rs`"
        self.assertEqual(len(NAMED.findall(there)), 3)
        self.assertEqual(not_there(there), [])
        for text in ["`in_thread` in `matrix/mod.rs`", "`home` in `matrix/nowhere.rs`"]:
            self.assertEqual(len(not_there(text)), 1, text)
            self.assertEqual(not_there(f"```\n{text}\n```\n"), [], "an example is no claim")

    def test_a_broken_link_is_found(self):
        page = ROOT / "docs" / "README.md"
        for link in ["NOWHERE.md", "../NOWHERE.md", "INSTALL.md#no-such-heading", "#no-such-heading"]:
            self.assertEqual(len(broken(page, f"See [the page]({link}).")), 1, link)
        text = (
            "## What it is, and `why`\n[a](#what-it-is-and-why) [b](https://example.org/x)"
            " `[c](NOWHERE.md)`\n```\n[d](NOWHERE.md)\n```\n"
        )
        self.assertEqual(links(text), ["#what-it-is-and-why"])
        self.assertEqual(anchors(text + "## Twice\n## Twice\n"), {"what-it-is-and-why", "twice", "twice-1"})


if __name__ == "__main__":
    sys.exit(unittest.main())
