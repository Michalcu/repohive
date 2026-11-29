#!/usr/bin/env bash
# Creates a made-up multi-repo workspace for trying RepoHive.
#
#   scripts/make-test-workspace.sh <dir>
#
# Layout:
#   <dir>/                       root repository (modified README, ignored build output)
#   <dir>/services/api           feature branch, 2 commits to push, 1 only on the
#                                server, a merge in history, uncommitted changes
#   <dir>/services/api-release   worktree of services/api
#   <dir>/services/web app       space in the path, untracked files
#   <dir>/libs/core              submodule vendor/lib#stable in detached HEAD,
#                                with a new commit inside the submodule
#   <dir>/docs                   plain folder without git
# Bare "server" repositories go to <dir>-remotes.
set -euo pipefail

target=${1:?usage: $0 <dir>}
if [[ -e "$target" ]]; then
    echo "$target already exists" >&2
    exit 1
fi
mkdir -p "$target"
target=$(cd "$target" && pwd)
remotes="$target-remotes"
mkdir -p "$remotes"

export GIT_AUTHOR_NAME="Test User" GIT_AUTHOR_EMAIL="test@example.invalid"
export GIT_COMMITTER_NAME="Test User" GIT_COMMITTER_EMAIL="test@example.invalid"
git() { command git -c init.defaultBranch=main -c protocol.file.allow=always "$@"; }

commit() { # dir message
    git -C "$1" add -A
    git -C "$1" commit -q -m "$2"
}

# Root repository; nested repositories live in ignored folders.
git init -q "$target"
cat > "$target/.gitignore" <<'IGN'
services/
libs/
build-output/
IGN
printf '# Workspace\n\nTry RepoHive here.\n' > "$target/README.md"
printf 'Agent instructions go here.\n' > "$target/CLAUDE.md"
mkdir -p "$target/docs"
printf 'Plain folder, no git.\n' > "$target/docs/notes.md"
commit "$target" "Initial workspace"
printf '\nNew line from an agent.\n' >> "$target/README.md"
mkdir -p "$target/build-output"
printf 'generated\n' > "$target/build-output/gen.txt"
printf 'SECRET=1\n' > "$target/build-output/local.env"

# services/api with a server copy.
api="$target/services/api"
git init -q --bare "$remotes/api.git"
git clone -q "$remotes/api.git" "$api" 2>/dev/null
mkdir -p "$api/src"
printf 'fn main() {}\n' > "$api/src/main.rs"
printf 'name = "api"\n' > "$api/Cargo.toml"
commit "$api" "Start api"
git -C "$api" push -q origin main
git -C "$api" switch -q -c topic
printf 'pub fn topic() {}\n' > "$api/src/topic.rs"
commit "$api" "Add topic module"
git -C "$api" switch -q main
printf '# api\n' > "$api/README.md"
commit "$api" "Add readme"
git -C "$api" merge -q --no-ff topic -m "Merge topic"
git -C "$api" push -q origin main
git -C "$api" switch -q -c feature/login
git -C "$api" push -q -u origin feature/login 2>/dev/null
# One commit only on the server: made in a second clone.
other="$remotes/api-other"
git clone -q -b feature/login "$remotes/api.git" "$other" 2>/dev/null
printf 'server side\n' > "$other/SERVER.md"
commit "$other" "Change made by a colleague"
git -C "$other" push -q origin feature/login
git -C "$api" fetch -q
printf 'pub fn login() {}\n' > "$api/src/login.rs"
commit "$api" "Add login"
printf 'pub fn logout() {}\n' >> "$api/src/login.rs"
commit "$api" "Add logout"
printf 'fn main() { println!("hi"); }\n' > "$api/src/main.rs"
printf 'notes\n' > "$api/TODO.txt"
git -C "$api" mv README.md "README#api.md"

# Worktree next to it.
git -C "$api" worktree add -q -b release "$target/services/api-release" main

# Folder with a space.
web="$target/services/web app"
git init -q "$web"
printf '<h1>web</h1>\n' > "$web/index.html"
commit "$web" "Start web"
mkdir -p "$web/assets"
printf 'body{}\n' > "$web/assets/site.css"

# libs/core with a submodule in a folder with '#'.
git init -q --bare "$remotes/lib.git"
seed="$remotes/lib-seed"
git clone -q "$remotes/lib.git" "$seed" 2>/dev/null
printf 'int lib(void) { return 1; }\n' > "$seed/lib.c"
commit "$seed" "Lib v1"
git -C "$seed" push -q origin main
core="$target/libs/core"
git init -q "$core"
printf 'core\n' > "$core/core.txt"
commit "$core" "Start core"
git -C "$core" submodule add -q "$remotes/lib.git" "vendor/lib#stable" 2>/dev/null
commit "$core" "Add lib submodule"
git -C "$core/vendor/lib#stable" checkout -q --detach
printf 'int lib(void) { return 2; }\n' > "$core/vendor/lib#stable/lib.c"
commit "$core/vendor/lib#stable" "Local lib change"

echo "Workspace ready: $target"
