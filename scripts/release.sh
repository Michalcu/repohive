#!/usr/bin/env bash
# Publishes a new version.
#
#   scripts/release.sh 0.2.0 "What is new"              GitHub release + update server
#   scripts/release.sh --no-server 0.2.0 "What is new"  GitHub release only
#   scripts/release.sh --local 0.2.0 "What is new"      build here, update server only
#
# Default: sets the version, runs the checks, commits "Release X", tags vX and
# pushes. GitHub Actions builds the packages and creates the release. The
# script waits for it, downloads the packages, signs latest.json and attaches
# it to the release (the app updates from there), then publishes the same
# packages on the update server (packaging/update-server, nginx in Docker).
#
# Needs: gh (logged in), the signing key (cargo run -p release-tool -- keygen),
# and Docker for the update server.
set -euo pipefail
cd "$(dirname "$0")/.."

mode=github
server=1
while [[ ${1:-} == --* ]]; do
    case "$1" in
        --local) mode=local ;;
        --no-server) server=0 ;;
        *) echo "unknown option $1" >&2; exit 2 ;;
    esac
    shift
done
version=${1:-}
notes=${2:-}
if [[ ! $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "usage: $0 [--local | --no-server] <version X.Y.Z> [notes]" >&2
    exit 2
fi

step() { printf '\n\033[1;34m==> %s\033[0m\n' "$*"; }

www=packaging/update-server/www
compose=packaging/update-server/compose.yaml
dist="dist/$version"
tag="v$version"

step "Signing key"
if [[ ! -s packaging/update-key.pub ]]; then
    echo "packaging/update-key.pub is missing; create the key: cargo run -p release-tool -- keygen" >&2
    exit 1
fi
cargo run -q -p release-tool -- check

if [[ $mode == github ]]; then
    command -v gh >/dev/null || { echo "gh is missing" >&2; exit 1; }
    if ! git diff --quiet || ! git diff --cached --quiet; then
        echo "The working tree has uncommitted changes; commit or stash them first." >&2
        exit 1
    fi
    if git rev-parse -q --verify "refs/tags/$tag" >/dev/null; then
        echo "Tag $tag exists already." >&2
        exit 1
    fi
fi

step "Version $version"
sed -i -E "0,/^version = \"[^\"]+\"/s//version = \"$version\"/" Cargo.toml
cargo metadata --format-version 1 >/dev/null  # updates Cargo.lock

scripts/ci.sh

if [[ $mode == local ]]; then
    scripts/package.sh all
else
    step "Commit, tag and push"
    git commit -q -am "Release $version"
    git tag -a "$tag" -m "RepoHive $version"
    git push -q origin HEAD "$tag"

    step "GitHub builds the packages"
    run=""
    for _ in $(seq 30); do
        run=$(gh run list --workflow release.yml --branch "$tag" --limit 1 --json databaseId --jq '.[0].databaseId // empty')
        [[ -n $run ]] && break
        sleep 5
    done
    [[ -n $run ]] || { echo "The release workflow did not start." >&2; exit 1; }
    gh run watch "$run" --exit-status --interval 30 >/dev/null
    echo "Workflow $run finished."

    step "Signed update description"
    rm -rf "$dist"
    mkdir -p "$dist"
    gh release download "$tag" -D "$dist" \
        --pattern '*.deb' --pattern '*.pkg.tar.zst' --pattern '*.exe' --pattern '*.zip' --pattern SHA256SUMS
    (cd "$dist" && sha256sum -c --quiet SHA256SUMS)
    cargo run -q --release -p release-tool -- github --version "$version" --dist "$dist" --notes "$notes"
    gh release upload "$tag" "$dist/latest.json" "$dist/latest.json.sig" --clobber
    if [[ -n $notes ]]; then
        body=$(gh release view "$tag" --json body --jq .body)
        gh release edit "$tag" --notes "$notes"$'\n\n'"$body" >/dev/null
    fi
    gh release view "$tag" --json url --jq .url
fi

if [[ $server == 1 ]]; then
    step "Update server"
    mkdir -p "$www"
    cargo run -q --release -p release-tool -- publish \
        --version "$version" --dist "$dist" --www "$www" --notes "$notes"
    if command -v docker >/dev/null; then
        docker compose -f "$compose" up -d --quiet-pull
        port=$(docker compose -f "$compose" port web 80 | cut -d: -f2)
        echo "Serving on port $port: http://<address of this computer>:$port/"
    else
        echo "Docker is missing; the files are in $www."
    fi
fi

if [[ $mode == local ]]; then
    echo "Remember to commit the version change (Cargo.toml, Cargo.lock)."
fi
