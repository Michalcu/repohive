#!/usr/bin/env bash
# Local checks of RepoHive.
#
#   scripts/ci.sh             formatting, clippy, tests
#   scripts/ci.sh --windows   + clippy for Windows (cross-compiled, checks cfg(windows) code)
#
# Stops at the first failure; usable as a git pre-push hook.
set -euo pipefail
cd "$(dirname "$0")/.."

windows=0
for arg in "$@"; do
    case "$arg" in
        --windows) windows=1 ;;
        *) echo "usage: $0 [--windows]" >&2; exit 2 ;;
    esac
done

step() { printf '\n\033[1;34m==> %s\033[0m\n' "$*"; }
started=$SECONDS

step "Formatting (cargo fmt --check)"
cargo fmt --all -- --check

step "Clippy (host)"
cargo clippy --workspace --all-targets -- -D warnings

step "Tests"
cargo test --workspace --quiet

step "Translations cover every UI string"
python3 -I scripts/check-translations.py

if [[ $windows == 1 ]]; then
    if ! command -v x86_64-w64-mingw32-gcc >/dev/null; then
        echo "mingw-w64 is missing (sudo apt install mingw-w64)" >&2
        exit 1
    fi
    step "Clippy (Windows, x86_64-pc-windows-gnu)"
    cargo clippy --workspace --all-targets --target x86_64-pc-windows-gnu -- -D warnings
fi

printf '\n\033[1;32mAll checks passed in %d s\033[0m\n' $((SECONDS - started))
