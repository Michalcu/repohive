#!/usr/bin/env bash
# Runs the tests on Windows: builds them for x86_64-pc-windows-gnu, copies
# them into a Windows computer reached over SSH and runs them there.
#
#   scripts/windows-tests.sh [-F ssh_config] HOST [cargo test filter]
#   scripts/windows-tests.sh --stage DIR [cargo test filter]
#
# The computer needs OpenSSH Server and Git for Windows (the tests use git).
# Everything lands in %LOCALAPPDATA%\repohive-tests, replaced on each run.
#
# --stage only builds: DIR gets the test programs, the agent, the fake
# claude and run.ps1, which runs them all from wherever DIR is copied
# (`powershell -ExecutionPolicy Bypass -File DIR\run.ps1`). CI runs them so
# on a Windows runner.
set -euo pipefail
cd "$(dirname "$0")/.."

usage="usage: scripts/windows-tests.sh [-F ssh_config] HOST [filter] | --stage DIR [filter]"
ssh_args=()
stage_only=""
if [[ ${1:-} == --stage ]]; then
    stage_only=${2:?$usage}
    shift 2
elif [[ ${1:-} == -F ]]; then
    ssh_args=(-F "$2")
    shift 2
fi
if [[ -z $stage_only ]]; then
    host=${1:?$usage}
    shift
fi
filter=${1:-}
target=x86_64-pc-windows-gnu

if [[ -n $stage_only ]]; then
    mkdir -p "$stage_only"
    stage=$(cd "$stage_only" && pwd)
else
    stage=$(mktemp -d)
    trap 'rm -r "$stage"' EXIT
fi

echo "Building the tests for $target…"
cargo build --release -p agent --target "$target" --quiet
cargo test --workspace --exclude desktop --target "$target" --no-run --quiet \
    --message-format=json-render-diagnostics >"$stage/build.json"
mapfile -t tests < <(python3 -I -c 'import json, sys
for line in open(sys.argv[1]):
    try: m = json.loads(line)
    except ValueError: continue
    if m.get("reason") == "compiler-artifact" and m.get("profile", {}).get("test") and m.get("executable"):
        print(m["executable"])' "$stage/build.json")
rm "$stage/build.json"
[[ ${#tests[@]} -gt 0 ]] || { echo "no test binaries were built" >&2; exit 1; }
cp "target/$target/release/repohive-agent.exe" scripts/fake-claude.ps1 "$stage/"
for test in "${tests[@]}"; do cp "$test" "$stage/"; done

# The runner: every test program in its own folder, with the agent and the
# fake claude named; exit code 1 when one fails.
{
    echo '$ProgressPreference = "SilentlyContinue"'
    echo '$dir = $PSScriptRoot'
    echo '$env:REPOHIVE_AGENT_EXE = Join-Path $dir "repohive-agent.exe"'
    echo '$env:REPOHIVE_FAKE_CLAUDE = Join-Path $dir "fake-claude.ps1"'
    echo '$env:Path = "$env:ProgramFiles\Git\cmd;$env:Path"'
    echo 'Set-Location $dir'
    echo '$failed = @()'
    printf '$filter = "%s"\n' "$filter"
    echo 'foreach ($test in Get-ChildItem $dir -Filter "*.exe" | Where-Object { $_.Name -ne "repohive-agent.exe" }) {'
    echo '    "=== $($test.Name)"'
    echo '    $arguments = @("--test-threads=1")'
    echo '    if ($filter) { $arguments += $filter }'
    echo '    & $test.FullName @arguments 2>&1 | ForEach-Object { "$_" }'
    echo '    if ($LASTEXITCODE -ne 0) {'
    echo '        # A program that did not start ends with an NTSTATUS, e.g.'
    echo '        # 0xC0000135 for a missing DLL.'
    echo '        "exit code $LASTEXITCODE (0x{0:X8})" -f $LASTEXITCODE'
    echo '        $failed += $test.Name'
    echo '    }'
    echo '}'
    echo 'if ($failed.Count) { "FAILED: $($failed -join ", ")"; exit 1 }'
    echo '"All Windows tests passed."'
} > "$stage/run.ps1"

if [[ -n $stage_only ]]; then
    echo "${#tests[@]} test programs in $stage; run $stage/run.ps1 on Windows."
    exit 0
fi

ssh=(ssh "${ssh_args[@]}" -o BatchMode=yes "$host")
echo "Copying ${#tests[@]} test binaries to $host…"
"${ssh[@]}" 'powershell -NoProfile -NonInteractive -Command "$d = Join-Path $env:LOCALAPPDATA repohive-tests; if (Test-Path $d) { Remove-Item -Recurse -Force $d }; New-Item -ItemType Directory $d | Out-Null"'
scp -q "${ssh_args[@]}" "$stage"/* "$host:AppData/Local/repohive-tests/"
"${ssh[@]}" 'powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "%LOCALAPPDATA%\repohive-tests\run.ps1"'
