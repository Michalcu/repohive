#!/usr/bin/env python3
"""Fails when a UI string has no entry in a translation file.

    python3 -I scripts/check-translations.py
"""

import pathlib
import re
import subprocess
import sys

root = pathlib.Path(__file__).resolve().parent.parent
template = subprocess.run(
    [sys.executable, "-I", str(root / "scripts" / "extract-strings.py")],
    capture_output=True, text=True, check=True,
).stdout
wanted = set(re.findall(r'^msgid "(.+)"$', template, re.M))

failed = False
for po in sorted((root / "crates" / "desktop" / "lang").glob("*/LC_MESSAGES/*.po")):
    text = po.read_text(encoding="utf-8")
    entries = dict(re.findall(r'^msgid "(.+)"\n(?:msgid_plural .*\n)?msgstr(?:\[0\])? "(.*)"$', text, re.M))
    missing = sorted(m for m in wanted if not entries.get(m))
    if missing:
        failed = True
        print(f"{po.relative_to(root)}: {len(missing)} untranslated:")
        for message in missing:
            print(f"  {message}")
sys.exit(1 if failed else 0)
