#!/usr/bin/env python3
"""Lists the translatable strings of the Slint UI as a gettext template.

    python3 -I scripts/extract-strings.py > /tmp/desktop.pot

Handles @tr("text"), @tr("ctx" => "text") and @tr("one" | "many" % n).
Use it to find strings missing from crates/desktop/lang/*/LC_MESSAGES/desktop.po.
"""

import pathlib
import re
import sys

STRING = r'"((?:[^"\\]|\\.)*)"'
PATTERN = re.compile(r"@tr\(\s*(?:" + STRING + r"\s*=>\s*)?" + STRING + r"(?:\s*\|\s*" + STRING + r"\s*%)?")


def main():
    root = pathlib.Path(__file__).resolve().parent.parent / "crates" / "desktop" / "ui"
    seen = {}
    for path in sorted(root.glob("*.slint")):
        text = path.read_text(encoding="utf-8")
        for match in PATTERN.finditer(text):
            context, singular, plural = match.groups()
            key = (context, singular, plural)
            line = text.count("\n", 0, match.start()) + 1
            seen.setdefault(key, []).append(f"{path.name}:{line}")
    out = sys.stdout
    out.write('msgid ""\nmsgstr ""\n"Content-Type: text/plain; charset=UTF-8\\n"\n\n')
    for (context, singular, plural), places in seen.items():
        out.write(f"#: {' '.join(places)}\n")
        if context:
            out.write(f'msgctxt "{context}"\n')
        out.write(f'msgid "{singular}"\n')
        if plural:
            out.write(f'msgid_plural "{plural}"\nmsgstr[0] ""\nmsgstr[1] ""\n\n')
        else:
            out.write('msgstr ""\n\n')


if __name__ == "__main__":
    main()
