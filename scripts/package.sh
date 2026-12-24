#!/usr/bin/env bash
# Builds installable packages into dist/<version>/.
#
#   scripts/package.sh            Linux and Windows
#   scripts/package.sh linux      .deb + pacman (.pkg.tar.zst) + AppImage
#   scripts/package.sh windows    .exe (zip) + installer (NSIS)
#
# Tools: cargo-deb, zstd (pacman), appimagetool (AppImage), mingw-w64 and nsis (Windows).
# A missing optional tool skips its package with a warning.
set -euo pipefail
cd "$(dirname "$0")/.."

target=${1:-all}
case "$target" in
    linux | windows | all) ;;
    *) echo "usage: $0 [linux|windows|all]" >&2; exit 2 ;;
esac

step() { printf '\n\033[1;34m==> %s\033[0m\n' "$*"; }
warn() { printf '\033[1;33m!  %s\033[0m\n' "$*" >&2; }
have() { command -v "$1" >/dev/null; }

version=$(cargo metadata --no-deps --format-version 1 |
    python3 -I -c 'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"]=="desktop"))')
dist="dist/$version"
mkdir -p "$dist"
echo "RepoHive $version -> $dist"

# The agents RepoHive installs on servers it connects to: static Linux
# binaries, linked by rust-lld (no C toolchain for the targets needed), and
# the Windows one (mingw-w64).
agent_targets=(x86_64-unknown-linux-musl aarch64-unknown-linux-musl)
windows_agent=x86_64-pc-windows-gnu
agents_built=0
build_agents() {
    [[ $agents_built == 1 ]] && return
    step "Remote agents (${agent_targets[*]} $windows_agent)"
    local agent
    for agent in "${agent_targets[@]}"; do
        local variable="CARGO_TARGET_$(echo "$agent" | tr 'a-z-' 'A-Z_')_LINKER"
        env "$variable=rust-lld" cargo build --release -p agent --target "$agent"
        install -Dm755 "target/$agent/release/repohive-agent" "target/agents/$agent/repohive-agent"
    done
    if ! have x86_64-w64-mingw32-gcc; then
        echo "mingw-w64 is missing (sudo apt install mingw-w64): the Windows agent is needed" >&2
        exit 1
    fi
    cargo build --release -p agent --target "$windows_agent"
    install -Dm755 "target/$windows_agent/release/repohive-agent.exe" "target/agents/$windows_agent/repohive-agent.exe"
    agents_built=1
}

package_linux() {
    build_agents
    step "Release build (Linux)"
    cargo build --release -p desktop

    if have cargo-deb; then
        step ".deb"
        cargo deb -p desktop --no-build --output "$dist/" | tail -1
    else
        warn "cargo-deb is missing (cargo install cargo-deb); .deb skipped"
    fi

    if have zstd; then
        step "pacman package (Arch, CachyOS, Manjaro)"
        python3 -I scripts/build_pacman.py "$version" target/release/repohive "$dist" >/dev/null
    else
        warn "zstd is missing (sudo apt install zstd); pacman package skipped"
    fi

    if have appimagetool; then
        step "AppImage"
        local appdir=target/appimage/AppDir
        rm -rf "$appdir"
        install -Dm755 target/release/repohive "$appdir/usr/bin/repohive"
        install -Dm644 packaging/linux/repohive.desktop "$appdir/usr/share/applications/repohive.desktop"
        install -Dm644 packaging/icons/repohive.png "$appdir/usr/share/icons/hicolor/256x256/apps/repohive.png"
        install -Dm644 docs/THIRD-PARTY-LICENSES.html "$appdir/usr/share/doc/repohive/THIRD-PARTY-LICENSES.html"
        local agent
        for agent in "${agent_targets[@]}"; do
            install -Dm755 "target/agents/$agent/repohive-agent" "$appdir/usr/lib/repohive/agents/$agent/repohive-agent"
        done
        install -Dm644 "target/agents/$windows_agent/repohive-agent.exe" "$appdir/usr/lib/repohive/agents/$windows_agent/repohive-agent.exe"
        cp packaging/linux/repohive.desktop packaging/icons/repohive.png "$appdir/"
        ln -s usr/bin/repohive "$appdir/AppRun"
        # Without FUSE (containers, CI) appimagetool runs extracted.
        ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 appimagetool --no-appstream "$appdir" \
            "$dist/RepoHive-$version-x86_64.AppImage" >/dev/null
    else
        warn "appimagetool is missing; AppImage skipped"
    fi
}

package_windows() {
    if ! have x86_64-w64-mingw32-gcc; then
        warn "mingw-w64 is missing (sudo apt install mingw-w64); Windows build skipped"
        return
    fi
    build_agents
    step "Release build (Windows, cross-compiled)"
    cargo build --release -p desktop --target x86_64-pc-windows-gnu
    local exe=target/x86_64-pc-windows-gnu/release/repohive.exe

    step "Portable build (.zip)"
    python3 -I - "$exe" "$dist/repohive-$version-windows-x86_64.zip" <<'PY'
import sys, zipfile
exe, out = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as z:
    z.write(exe, "RepoHive/repohive.exe")
    z.write("LICENSE", "RepoHive/LICENSE.txt")
    z.write("docs/THIRD-PARTY-LICENSES.html", "RepoHive/THIRD-PARTY-LICENSES.html")
    for target in ("x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"):
        z.write(f"target/agents/{target}/repohive-agent", f"RepoHive/agents/{target}/repohive-agent")
    z.write("target/agents/x86_64-pc-windows-gnu/repohive-agent.exe",
            "RepoHive/agents/x86_64-pc-windows-gnu/repohive-agent.exe")
PY

    if have makensis; then
        step "Installer (NSIS)"
        makensis -V2 -DVERSION="$version" -DEXE="$PWD/$exe" -DROOT="$PWD" \
            -DOUTFILE="$PWD/$dist/repohive-$version-setup.exe" packaging/windows/installer.nsi
    else
        warn "nsis is missing (sudo apt install nsis); installer skipped"
    fi
}

[[ $target == linux || $target == all ]] && package_linux
[[ $target == windows || $target == all ]] && package_windows

step "Checksums"
(cd "$dist" && find . -maxdepth 1 -type f ! -name SHA256SUMS -printf '%P\n' | sort | xargs -r sha256sum >SHA256SUMS)
ls -lh "$dist"
