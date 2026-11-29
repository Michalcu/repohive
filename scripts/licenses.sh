#!/usr/bin/env bash
# Regenerates docs/THIRD-PARTY-LICENSES.html, the licenses of the libraries
# built into RepoHive. Run it after changing dependencies; the packages
# include the file.
#
# Needs cargo-about: cargo install --locked cargo-about --features cli
set -euo pipefail
cd "$(dirname "$0")/.."
out=docs/THIRD-PARTY-LICENSES.html
cargo about generate about.hbs -o "$out" 2> >(grep -v "LicenseRef-Slint-Royalty-free-2.0 has no license file" >&2)

# cargo-about cannot read Slint's license, which lives in LICENSES/ of each
# Slint crate; add it from the downloaded sources.
metadata=$(mktemp)
trap 'rm -f "$metadata"' EXIT
cargo metadata --format-version 1 >"$metadata"
python3 -I - "$out" "$metadata" <<'PY'
import html, json, os, sys
out = sys.argv[1]
packages = json.load(open(sys.argv[2], encoding="utf-8"))["packages"]
slint = sorted(
    (p for p in packages if "LicenseRef-Slint-Royalty-free-2.0" in (p.get("license") or "")),
    key=lambda p: p["name"],
)
if not slint:
    sys.exit(0)
text = open(os.path.join(os.path.dirname(slint[0]["manifest_path"]), "LICENSES",
                         "LicenseRef-Slint-Royalty-free-2.0.md"), encoding="utf-8").read()
used_by = "".join(
    f'  <li><a href="https://crates.io/crates/{p["name"]}">{p["name"]} {p["version"]}</a></li>\n'
    for p in slint
)
section = (
    '<h2 id="LicenseRef-Slint-Royalty-free-2.0">Slint Royalty-free Desktop, Mobile, and Web '
    'Applications License 2.0</h2>\n<p>Used by:</p>\n<ul>\n' + used_by + "</ul>\n<pre>"
    + html.escape(text) + "</pre>\n"
)
page = open(out, encoding="utf-8").read()
overview_item = ('<li><a href="#LicenseRef-Slint-Royalty-free-2.0">Slint Royalty-free License 2.0</a> '
                 f"({len(slint)})</li>\n")
page = page.replace("<h2>Overview</h2>\n<ul>\n", "<h2>Overview</h2>\n<ul>\n" + overview_item, 1)
page = page.replace("</body>", section + "</body>", 1)
open(out, "w", encoding="utf-8").write(page)
PY
echo "$out"
