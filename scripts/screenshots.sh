#!/usr/bin/env bash
# Takes the screenshots in docs/screenshots on a virtual display, with a
# made-up workspace and scripts/fake-claude.sh instead of Claude Code.
#
#   scripts/screenshots.sh
#
# Needs xvfb-run, python3-xlib, ImageMagick, git and curl. Nothing outside
# /tmp/repohive-demo is touched.
set -euo pipefail
cd "$(dirname "$0")/.."

demo=/tmp/repohive-demo
ws=$demo/shop-platform
out=docs/screenshots
rm -rf "$demo"
mkdir -p "$demo" "$out"
scripts/make-test-workspace.sh "$ws" >/dev/null
mkdir -p "$demo/data-pipeline" "$demo/infra-tools"

export REPOHIVE_CONFIG_DIR=$demo/config CLAUDE_CONFIG_DIR=$demo/claude LANG=en_US.UTF-8
python3 -I - "$demo" "$PWD/scripts/fake-claude.sh" <<'PY'
import hashlib, json, os, sys, time, uuid
demo, fake = sys.argv[1], sys.argv[2]
now = int(time.time() * 1000)
paths = [f"{demo}/shop-platform", f"{demo}/data-pipeline", f"{demo}/infra-tools"]
config = {
    "command": fake,
    "side_panel_width": 430,
    "workspaces": [{"path": p, "color": None, "last_opened_ms": now - i * 86_400_000} for i, p in enumerate(paths)],
}
os.makedirs(f"{demo}/config", exist_ok=True)
json.dump(config, open(f"{demo}/config/config.json", "w"), indent=2)
workspace_id = hashlib.sha1(paths[0].encode()).digest()[:8].hex()
names = ["Rate limiting for login", "Payment webhooks", "Core error types", "Release checklist", "Docs cleanup"]
tree = []
for name in names:
    key = str(uuid.uuid4())
    tree.append({"key": key, "claude_id": key, "name": name, "renamed": True})
os.makedirs(f"{demo}/config/workspaces/{workspace_id}", exist_ok=True)
json.dump({"tree": tree, "hidden_names": {}}, open(f"{demo}/config/workspaces/{workspace_id}/sessions.json", "w"), indent=2)
PY

cargo build -q -p desktop

row() { echo "120,$((98 + $1 * 34))"; }
snap() { # output, then steps
    local file=$1
    shift
    xvfb-run -a -s "-screen 0 1400x900x24" python3 scripts/ui_snapshot.py \
        --arg "$@" --wait 5 --settle 0.4 --out "$file" 2>/dev/null
}

steps=(
    # A session that works for a long time.
    --step "click:$(row 1)" --step key:Return --step "type:long Retry failed payment webhooks with backoff" --step key:Return --step sleep:1
    # A session that finishes while another one is shown.
    --step "click:$(row 2)" --step key:Return --step "type:edit libs/core/src/error.rs" --step key:Return
    --step "type:Unify the error types of the core library" --step key:Return
    # A session that waits for a permission.
    --step "click:$(row 3)" --step key:Return --step "type:ask" --step key:Return --step sleep:3
    # The session in front: two edits and a finished turn.
    --step "click:$(row 0)" --step key:Return
    --step "type:Add rate limiting to the login endpoint" --step key:Return --step sleep:3
    --step "type:edit services/api/src/login.rs" --step key:Return --step sleep:1
    --step "type:edit services/api/src/middleware/rate_limit.rs" --step key:Return --step sleep:1
    --step "type:edit services/api/tests/login_limits.rs" --step key:Return --step sleep:4
    --step "shot:$out/sessions.png"
    # The list of workspaces, with the states of the sessions above.
    --step click:1341,24 --step sleep:2 --step "shot:$out/home.png"
)
snap "$out/sessions-end.png" "$ws" "${steps[@]}"

# Git overview with one repository open and a diff.
snap "$out/git-overview.png" "$ws" --step click:1020,30 --step sleep:3 --step click:300,281 --step sleep:1 \
    --step click:330,365 --step sleep:2

# Commits of a repository with its branch graph.
snap "$out/commits.png" "$ws" --step "click:$(row 0)" --step sleep:3 --step click:1096,98 --step sleep:2 \
    --step click:1180,137 --step type:api --step key:Return --step sleep:3 --step click:600,600 --step sleep:1

# The session's plan next to its terminal.
snap "$out/plan.png" "$ws" --step "click:$(row 0)" --step sleep:3 --step key:Return \
    --step type:plan --step key:Return --step sleep:3 --step click:1328,66 --step sleep:2

# A shell below the session. A home of its own gives it a neutral prompt
# instead of the user's name and computer.
mkdir -p "$demo/home"
printf "PS1='\$ '\n" >"$demo/home/.profile"
HOME=$demo/home SHELL=/bin/sh snap "$out/terminal.png" "$ws" --step "click:$(row 0)" --step sleep:3 \
    --step key:Return --step "type:Run the login tests and fix what fails" --step key:Return --step sleep:3 \
    --step key:ctrl+shift+t --step sleep:2 --step "type:cd services/api" --step key:Return \
    --step "type:git --no-pager log --oneline --graph --all -6" --step key:Return --step sleep:1

# Settings, at the keyboard shortcuts.
snap "$out/settings.png" "$ws" --step click:1082,24 --step sleep:2 --step click:100,232 --step sleep:2

# The start screen opens over the workspace window; keep only its cards.
convert "$out/home.png" -crop 860x360+0+0 +repage "$out/home.png"

rm -f "$out/sessions-end.png"
echo "Screenshots in $out:"
ls "$out"
