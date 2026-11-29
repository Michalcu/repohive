#!/usr/bin/env bash
# Publishes a new version on the update server.
#
#   scripts/release.sh 0.2.0 "What is new (optional)"
#
# Sets the version of the workspace, runs the checks, builds the packages
# (scripts/package.sh), signs them, copies them to packaging/update-server/www
# and starts the server (nginx in Docker). Commit the version change afterwards.
set -euo pipefail
cd "$(dirname "$0")/.."

version=${1:-}
notes=${2:-}
if [[ ! $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "usage: $0 <version X.Y.Z> [notes]" >&2
    exit 2
fi

step() { printf '\n\033[1;34m==> %s\033[0m\n' "$*"; }

www=packaging/update-server/www
compose=packaging/update-server/compose.yaml

step "Signing key"
if [[ ! -s packaging/update-key.pub ]]; then
    echo "packaging/update-key.pub is missing; create the key: cargo run -p release-tool -- keygen" >&2
    exit 1
fi
# Check the key before the long build.
cargo run -q -p release-tool -- check

step "Version $version"
sed -i -E "0,/^version = \"[^\"]+\"/s//version = \"$version\"/" Cargo.toml
cargo metadata --format-version 1 >/dev/null  # updates Cargo.lock

scripts/ci.sh
scripts/package.sh all

step "Publishing"
mkdir -p "$www"
cargo run -q --release -p release-tool -- publish \
    --version "$version" --dist "dist/$version" --www "$www" --notes "$notes"

step "Update server"
docker compose -f "$compose" up -d --quiet-pull
port=$(docker compose -f "$compose" port web 80 | cut -d: -f2)
echo "Serving on port $port: http://<address of this computer>:$port/"
echo "Remember to commit the version change (Cargo.toml, Cargo.lock)."
