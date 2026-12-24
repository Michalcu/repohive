# Stand-in for `claude` on Windows, the same as fake-claude.sh. Set the
# session command to
#   powershell -NoProfile -ExecutionPolicy Bypass -File C:\path\fake-claude.ps1
# It calls the hooks and the status line from the --settings file and reads
# commands:
#   any text        simulates a short turn (UserPromptSubmit ... Stop)
#   long TEXT       a turn that keeps working for five minutes
#   edit PATH       simulates an Edit of PATH (PostToolUse) and appends to the file
#   ask             ends in waiting for a permission (Notification)
#   plan            writes a plan to plans\ and names it in the transcript (plan mode)
#   exit            ends the process
#
# Command hooks run as Claude Code runs them on Windows: with Git Bash when
# it is installed, otherwise with PowerShell (FAKE_CLAUDE_SHELL=powershell
# forces PowerShell). With CLAUDE_CONFIG_DIR set explicitly it also writes a
# small transcript there. FAKE_CLAUDE_DEBUG=1 prints the arguments.
$ErrorActionPreference = 'Continue'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = New-Object Text.UTF8Encoding $false
[Console]::InputEncoding = New-Object Text.UTF8Encoding $false
# What is piped into hook commands: UTF-8 without a byte order mark.
$OutputEncoding = New-Object Text.UTF8Encoding $false

$settings = ''
$session = ''
$mode = 'new'
for ($i = 0; $i -lt $args.Count; $i++) {
    switch ($args[$i]) {
        '--settings' { $settings = $args[$i + 1] }
        '--session-id' { $session = $args[$i + 1] }
        '--resume' { $session = $args[$i + 1]; $mode = 'resumed' }
    }
}

# Windows PowerShell reads a script without a BOM in the ANSI code page, so
# the symbols are built from their code points.
$e = [char]27
$dot = [char]0x25CF; $mid = [char]0x00B7; $ellipsis = [char]0x2026; $corner = [char]0x23BF
$dim = "$e[2m"; $bold = "$e[1m"; $green = "$e[32m"; $yellow = "$e[33m"; $blue = "$e[34m"; $reset = "$e[0m"
$short = if ($session.Length -ge 8) { $session.Substring(0, 8) } else { $session }
[Console]::Out.Write("${bold}fake-claude${reset} ${dim}$mid session $short $mid $mode${reset}`n")
if ($env:FAKE_CLAUDE_DEBUG -eq '1') {
    [Console]::Out.Write("args: $($args -join ' ')`n")
    [Console]::Out.Write("cwd: $((Get-Location).Path)`n")
}
[Console]::Out.Write("`n")

$config = $null
if ($settings -and (Test-Path -LiteralPath $settings)) {
    $config = Get-Content -Raw -LiteralPath $settings | ConvertFrom-Json
}
$hookUrl = ''; $hookCommand = ''; $statusCommand = ''
if ($config) {
    $stop = $config.hooks.Stop[0].hooks[0]
    if ($stop.url) { $hookUrl = $stop.url }
    if ($stop.command) { $hookCommand = $stop.command }
    if ($config.statusLine) { $statusCommand = $config.statusLine.command }
}
$bash = Join-Path $env:ProgramFiles 'Git\bin\bash.exe'
$useBash = (Test-Path -LiteralPath $bash) -and ($env:FAKE_CLAUDE_SHELL -ne 'powershell')

function Run-Command($command, $body) {
    if ($useBash) {
        $body | & $bash -c $command *> $null
    } else {
        $body | powershell -NoProfile -NonInteractive -Command $command *> $null
    }
}

function Hook($event, $extra = '') {
    $body = "{`"hook_event_name`":`"$event`",`"session_id`":`"$session`"$extra}"
    if ($hookUrl) {
        try {
            Invoke-WebRequest -UseBasicParsing -Method Post -TimeoutSec 2 -ContentType 'application/json' -Body $body -Uri $hookUrl | Out-Null
        } catch {}
    } elseif ($hookCommand) {
        Run-Command $hookCommand $body
    }
}

function Status($used, $cost) {
    if (-not $statusCommand) { return }
    $body = "{`"model`":{`"display_name`":`"Fake Model`"},`"effort`":{`"level`":`"medium`"},`"context_window`":{`"context_window_size`":200000,`"used_percentage`":$used},`"cost`":{`"total_cost_usd`":$cost}}"
    Run-Command $statusCommand $body
}

$cwd = (Get-Location).Path
$transcript = ''
if ($env:CLAUDE_CONFIG_DIR -and $session) {
    $encoded = $cwd -replace '[^a-zA-Z0-9]', '-'
    $folder = Join-Path $env:CLAUDE_CONFIG_DIR "projects\$encoded"
    New-Item -ItemType Directory -Force $folder | Out-Null
    $transcript = Join-Path $folder "$session.jsonl"
}

function Record($object) {
    if (-not $transcript) { return }
    $line = $object | ConvertTo-Json -Compress -Depth 10
    [IO.File]::AppendAllText($transcript, "$line`n", (New-Object Text.UTF8Encoding $false))
}

$script:titled = $false
function Remember-Prompt($text) {
    Record @{ type = 'user'; message = @{ content = $text } }
    if (-not $script:titled) {
        $title = $text.Substring(0, 1).ToUpper() + $text.Substring(1, [Math]::Min(59, $text.Length - 1))
        Record @{ type = 'ai-title'; aiTitle = $title }
        $script:titled = $true
    }
}

function Json-Text($text) {
    ($text | ConvertTo-Json -Compress)
}

$script:used = 3
$script:cost = 0
function Turn($text, $seconds) {
    Hook 'UserPromptSubmit' ",`"prompt`":$(Json-Text $text)"
    Remember-Prompt $text
    [Console]::Out.Write("${blue}$dot${reset} Thinking about: $text`n")
    $frames = 0x280B, 0x2819, 0x2839, 0x2838, 0x283C, 0x2834, 0x2826, 0x2827, 0x2807, 0x280F | ForEach-Object { [char]$_ }
    $end = (Get-Date).AddSeconds($seconds)
    $step = 0
    while ((Get-Date) -lt $end) {
        $left = [int]($end - (Get-Date)).TotalSeconds
        [Console]::Out.Write("`r${yellow}$($frames[$step % 10]) working$ellipsis (${left}s)${reset}")
        $step++
        Start-Sleep -Milliseconds 200
    }
    [Console]::Out.Write("`r$e[K${green}$dot${reset} Done.`n`n")
    $script:used += 7
    $script:cost += 9
    Status $script:used ('0.{0:D2}' -f ($script:cost % 100))
    Hook 'Stop'
}

$plan = @'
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
'@

Status 0 '0.00'
while ($true) {
    [Console]::Out.Write("${bold}>${reset} ")
    $line = [Console]::In.ReadLine()
    if ($null -eq $line) { exit 0 }
    if ($line -eq '') { continue }
    if ($line -eq 'exit') { exit 0 }
    if ($line -eq 'ask') {
        Hook 'UserPromptSubmit'
        [Console]::Out.Write("${blue}$dot${reset} Bash(cargo test --workspace)`n")
        [Console]::Out.Write("  ${yellow}Allow this command? (y/n)${reset}`n")
        Hook 'Notification' ',"notification_type":"permission_prompt"'
    } elseif ($line.StartsWith('edit ')) {
        $path = $line.Substring(5)
        if (-not [IO.Path]::IsPathRooted($path)) { $path = Join-Path $cwd $path }
        Hook 'UserPromptSubmit'
        New-Item -ItemType Directory -Force (Split-Path -Parent $path) | Out-Null
        [IO.File]::AppendAllText($path, "// edited by fake-claude`n")
        Record @{ type = 'assistant'; cwd = $cwd; message = @{ content = @(@{ type = 'tool_use'; name = 'Edit'; input = @{ file_path = $path } }) } }
        Hook 'PostToolUse' ",`"tool_name`":`"Edit`",`"tool_input`":{`"file_path`":$(Json-Text $path)}"
        $shown = if ($path.StartsWith("$cwd\")) { $path.Substring($cwd.Length + 1) } else { $path }
        [Console]::Out.Write("${green}$dot${reset} Update($shown)`n  ${dim}$corner  Added 1 line${reset}`n`n")
        Hook 'Stop'
    } elseif ($line -eq 'plan') {
        Hook 'UserPromptSubmit'
        if ($transcript) {
            $plans = Join-Path $env:CLAUDE_CONFIG_DIR 'plans'
            New-Item -ItemType Directory -Force $plans | Out-Null
            $planFile = Join-Path $plans "fake-plan-$short.md"
            [IO.File]::WriteAllText($planFile, $plan.Replace("`r`n", "`n") + "`n")
            Record @{ type = 'attachment'; attachment = @{ type = 'plan_mode'; planFilePath = $planFile } }
        }
        [Console]::Out.Write("${blue}$dot${reset} Here is the plan. Would you like to proceed?`n`n")
        Hook 'PostToolUse' ',"tool_name":"ExitPlanMode"'
        Hook 'Stop'
    } elseif ($line.StartsWith('long ')) {
        Turn $line.Substring(5) 300
    } else {
        Turn $line 2
    }
}
