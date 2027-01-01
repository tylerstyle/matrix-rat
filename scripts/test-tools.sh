#!/bin/sh
# Runs every Python tool test suite in the repository (used by scripts/check.sh and
# .forgejo/workflows/checks.yml so adding a suite wires both places at once).
set -eu
cd "$(dirname "$0")/.."
python3 -I -B web/tools/test_tools.py
python3 -I -B web/tools/test_check_modules.py
python3 -I -B web/tools/test_absent_words.py
python3 -I -B .forgejo/test_release.py
python3 -I -B fuzz/test_run.py
python3 -I -B scripts/test_typing_latency.py
python3 -I -B scripts/test_doc_links.py
python3 -I -B scripts/test_comments.py
