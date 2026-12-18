#!/usr/bin/env bash
# Stand-in for `claude` when trying RepoHive. Set it as the session command
# (full path) in the settings. It calls the hooks and the status line from the
# --settings file and reads commands:
#   any text        simulates a short turn (UserPromptSubmit ... Stop)
#   long TEXT       a turn that keeps working for five minutes
#   edit PATH       simulates an Edit of PATH (PostToolUse) and appends to the file
#   ask             ends in waiting for a permission (Notification)
#   plan            writes a plan to plans/ and names it in the transcript (plan mode)
#   exit            ends the process
#
# With CLAUDE_CONFIG_DIR set explicitly it also writes a small transcript
# there (first message, title, edits), so that titles and the attribution of
# edits work as with Claude Code. Without it nothing is written, so the real
# ~/.claude is never touched. FAKE_CLAUDE_DEBUG=1 prints the arguments.
set -uo pipefail

settings=""
session=""
mode="new"
args=("$@")
for ((i = 0; i < ${#args[@]}; i++)); do
    case "${args[i]}" in
        --settings) settings=${args[i + 1]:-} ;;
        --session-id) session=${args[i + 1]:-} ;;
        --resume) session=${args[i + 1]:-}; mode="resumed" ;;
    esac
done

dim=$'\e[2m' bold=$'\e[1m' green=$'\e[32m' yellow=$'\e[33m' blue=$'\e[34m' reset=$'\e[0m'
printf '%sfake-claude%s %s· session %s · %s%s\n' "$bold" "$reset" "$dim" "${session:0:8}" "$mode" "$reset"
if [[ ${FAKE_CLAUDE_DEBUG:-} == 1 ]]; then
    echo "args: $*"
    echo "cwd: $PWD"
fi
echo

json_get() { python3 -I -c 'import json,sys
d=json.load(open(sys.argv[1]))
for k in sys.argv[2].split("."):
    d=d[int(k)] if k.isdigit() else d[k]
print(d)' "$settings" "$1" 2>/dev/null; }

# HTTP hooks (local sessions) or command hooks (sessions run by the agent).
hook_url=$(json_get hooks.Stop.0.hooks.0.url)
hook_command=$(json_get hooks.Stop.0.hooks.0.command)
status_command=$(json_get statusLine.command)

hook() { # event [extra json]
    local body="{\"hook_event_name\":\"$1\",\"session_id\":\"$session\"${2:-}}"
    if [[ -n "$hook_url" ]]; then
        curl -s -m 2 -X POST -H 'Content-Type: application/json' --data "$body" "$hook_url" >/dev/null || true
    elif [[ -n "$hook_command" ]]; then
        printf '%s' "$body" | bash -c "$hook_command" >/dev/null 2>&1 || true
    fi
}

status() {
    [[ -n "$status_command" ]] || return 0
    printf '{"model":{"display_name":"Fake Model"},"effort":{"level":"medium"},"context_window":{"context_window_size":200000,"used_percentage":%s},"cost":{"total_cost_usd":%s}}' "$1" "$2" |
        bash -c "$status_command" >/dev/null 2>&1 || true
}

transcript=""
if [[ -n ${CLAUDE_CONFIG_DIR:-} && -n $session ]]; then
    encoded=$(printf '%s' "$PWD" | sed 's/[^a-zA-Z0-9]/-/g')
    mkdir -p "$CLAUDE_CONFIG_DIR/projects/$encoded"
    transcript="$CLAUDE_CONFIG_DIR/projects/$encoded/$session.jsonl"
fi

record() { # python expression building one JSON record from sys.argv
    [[ -n $transcript ]] || return 0
    python3 -I -c "import json,sys; print(json.dumps($1))" "${@:2}" >>"$transcript"
}

titled=0
remember_prompt() {
    record '{"type":"user","message":{"content":sys.argv[1]}}' "$1"
    if [[ $titled == 0 ]]; then
        record '{"type":"ai-title","aiTitle":sys.argv[1][:1].upper()+sys.argv[1][1:60]}' "$1"
        titled=1
    fi
}

used=3
cost=0
turn() { # text seconds
    local prompt=${1//\\/\\\\}
    prompt=${prompt//\"/\\\"}
    hook UserPromptSubmit ",\"prompt\":\"$prompt\""
    remember_prompt "$1"
    printf '%s●%s Thinking about: %s\n' "$blue" "$reset" "$1"
    local end=$((SECONDS + $2)) step=0
    local frames=(⠋ ⠙ ⠹ ⠸ ⠼ ⠴ ⠦ ⠧ ⠇ ⠏)
    while ((SECONDS < end)); do
        printf '\r%s%s working… (%ds)%s' "$yellow" "${frames[step % 10]}" "$((end - SECONDS))" "$reset"
        step=$((step + 1))
        sleep 0.2
    done
    printf '\r\e[K%s●%s Done.\n\n' "$green" "$reset"
    used=$((used + 7))
    cost=$((cost + 9))
    status "$used" "0.$(printf '%02d' $((cost % 100)))"
    hook Stop
}

status 0 0.00
while true; do
    printf '%s>%s ' "$bold" "$reset"
    IFS= read -r line || exit 0
    case "$line" in
        "") ;;
        exit) exit 0 ;;
        ask)
            hook UserPromptSubmit
            printf '%s●%s Bash(cargo test --workspace)\n' "$blue" "$reset"
            printf '  %sAllow this command? (y/n)%s\n' "$yellow" "$reset"
            hook Notification ',"notification_type":"permission_prompt"'
            ;;
        edit\ *)
            path=${line#edit }
            case "$path" in /*) ;; *) path="$PWD/$path" ;; esac
            hook UserPromptSubmit
            mkdir -p "$(dirname "$path")" && printf '// edited by fake-claude\n' >>"$path"
            record '{"type":"assistant","cwd":sys.argv[2],"message":{"content":[{"type":"tool_use","name":"Edit","input":{"file_path":sys.argv[1]}}]}}' "$path" "$PWD"
            hook PostToolUse ",\"tool_name\":\"Edit\",\"tool_input\":{\"file_path\":\"$path\"}"
            printf '%s●%s Update(%s)\n  %s⎿  Added 1 line%s\n\n' "$green" "$reset" "${path#"$PWD"/}" "$dim" "$reset"
            hook Stop
            ;;
        plan)
            # Plan mode: the plan as a file in plans/, named in the transcript.
            hook UserPromptSubmit
            if [[ -n $transcript ]]; then
                plan_file="$CLAUDE_CONFIG_DIR/plans/fake-plan-${session:0:8}.md"
                mkdir -p "$CLAUDE_CONFIG_DIR/plans"
                cat >"$plan_file" <<'PLAN'
# Rate limiting for login

## Context
Login has no limit, so a script can try passwords as fast as the API answers.

## Changes
- `services/api/src/middleware/rate_limit.rs`: a token bucket per IP and per
  account, 5 attempts per minute, kept in memory.
- `services/api/src/login.rs`: the middleware in front of `POST /login`; a
  blocked request gets `429` with `Retry-After`.
- `services/api/tests/login_limits.rs`: the sixth attempt within a minute is
  refused, a correct password after the wait works.

## Checks
1. `cargo test -p api`
2. Six wrong passwords against a local server, then the right one after 60 s.
PLAN
                record '{"type":"attachment","attachment":{"type":"plan_mode","planFilePath":sys.argv[1]}}' "$plan_file"
            fi
            printf '%s●%s Here is the plan. Would you like to proceed?\n\n' "$blue" "$reset"
            hook PostToolUse ',"tool_name":"ExitPlanMode"'
            hook Stop
            ;;
        long\ *) turn "${line#long }" 300 ;;
        *) turn "$line" 2 ;;
    esac
done
