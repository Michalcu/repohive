#!/usr/bin/env bash
# Stand-in for `claude` when trying RepoHive. Set it as the session command
# (full path) in the settings. It prints its arguments, calls the hooks and the
# status line from the --settings file, and reads commands:
#   any text   simulates a turn (UserPromptSubmit ... Stop)
#   edit PATH  simulates an Edit of PATH (PostToolUse) and touches the file
#   ask        ends in waiting for a permission (Notification)
#   exit       ends the process
set -uo pipefail

settings=""
session=""
args=("$@")
for ((i = 0; i < ${#args[@]}; i++)); do
    case "${args[i]}" in
        --settings) settings=${args[i + 1]:-} ;;
        --session-id | --resume) session=${args[i + 1]:-} ;;
    esac
done
echo "fake-claude $*"
echo "cwd: $PWD"

json_get() { python3 -I -c 'import json,sys
d=json.load(open(sys.argv[1]))
for k in sys.argv[2].split("."):
    d=d[int(k)] if k.isdigit() else d[k]
print(d)' "$settings" "$1" 2>/dev/null; }

hook_url=$(json_get hooks.Stop.0.hooks.0.url)
status_command=$(json_get statusLine.command)

hook() { # event [extra json]
    [[ -n "$hook_url" ]] || return 0
    local body="{\"hook_event_name\":\"$1\",\"session_id\":\"$session\"${2:-}}"
    curl -s -m 2 -X POST -H 'Content-Type: application/json' --data "$body" "$hook_url" >/dev/null || true
}

status() {
    [[ -n "$status_command" ]] || return 0
    printf '{"model":{"display_name":"Fake Model"},"effort":{"level":"medium"},"context_window":{"context_window_size":200000,"used_percentage":%s},"cost":{"total_cost_usd":0.12}}' "$1" |
        bash -c "$status_command" >/dev/null 2>&1 || true
}

status 0
used=3
while true; do
    printf '\e[1m> \e[0m'
    IFS= read -r line || exit 0
    case "$line" in
        exit) exit 0 ;;
        ask)
            hook UserPromptSubmit
            echo "Needs permission to run a command. (y/n)"
            hook Notification ',"notification_type":"permission_prompt"'
            ;;
        edit\ *)
            path=${line#edit }
            hook UserPromptSubmit
            mkdir -p "$(dirname "$path")" && printf 'edited by fake-claude\n' >> "$path"
            hook PostToolUse ",\"tool_name\":\"Edit\",\"tool_input\":{\"file_path\":\"$path\"}"
            echo "Edited $path"
            hook Stop
            ;;
        *)
            hook UserPromptSubmit
            for i in 1 2 3; do echo "working on: $line ($i)"; sleep 0.5; done
            used=$((used + 7))
            status "$used"
            hook Stop
            ;;
    esac
done
