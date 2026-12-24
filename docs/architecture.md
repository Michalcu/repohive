# Architecture

RepoHive is one process with several windows: the list of workspaces and one window per open
workspace. It is written in Rust with a [Slint](https://slint.dev) user interface.

```
crates/domain           types and rules without I/O: sessions, git status parsing,
                        commit graph layout, diff parsing, ownership of changes
crates/infrastructure   files, processes and network: configuration, pseudo-terminals,
                        terminal emulation, git, Claude Code transcripts, hook server, updates
crates/desktop          the Slint UI and the glue (binary `repohive`)
crates/protocol         messages between the app and its agent on another computer
crates/agent            `repohive-agent`, which runs sessions on another computer
crates/release-tool     signs and publishes updates
scripts/                packaging, releasing, checks, test workspace, fake claude
packaging/              .desktop file, icons, Windows installer, update server
```

## Threads

All application state lives on the UI thread (`desktop::app::App`, one `Workspace` per window).
Work that may take long runs on threads and hands its result back with
`slint::invoke_from_event_loop` (`app::post`):

- one reader thread and one waiter thread per terminal,
- the hook server thread,
- git overview, diffs, commit history and the list of transcripts on short-lived threads,
- the update check.

## Terminals

`infrastructure::terminal::Terminal` owns a pseudo-terminal (`portable-pty`, ConPTY on
Windows) and an emulated screen (`alacritty_terminal`). The reader thread feeds output into the
screen and marks the terminal as changed. On Unix the session command runs through the user's
login shell (`$SHELL -l -c 'exec <command> "$@"'`), because an app started from a desktop
environment does not get the PATH of the user's shell profile.

`desktop::terminal` draws the visible screen into an RGBA image (glyphs rasterized with `swash`
from system fonts found with `fontdb`, box drawing drawn as rectangles) and shows it in a Slint
`Image`. A 16 ms timer renders only when the visible terminal changed. Keys and mouse events
are translated into the sequences a terminal program expects (`terminal::input`). In programs
that track the mouse (Claude Code in full-screen mode) one wheel step sends several reports,
which is how the wheel speed setting works; `CLAUDE_CODE_SCROLL_SPEED` is fixed to 1.

Shortcuts go through one table, `desktop::keymap`: every action has an id, default keys and
the keys from `config.shortcuts` (only those that differ from the defaults are stored). A key
event becomes a chord like `Ctrl+Shift+K`; the terminals ask the table before translating a
key, and the session tree, the lists of changed files, the git overview and the settings page
pass the keys they do not use to Rust through a `shortcut` callback. The settings page
(`settings.slint`, `settings_page.rs`) works on the configuration directly: each change is
applied in memory at once and saved after a short pause in typing.

## Claude Code

- **Start.** A new session gets an ID from RepoHive: `claude --session-id <id>`. A session
  whose transcript exists is resumed: `claude --resume <id>`. Both get
  `--settings <data folder>/workspaces/<workspace id>/settings/<key>.json`.
- **Hooks.** That settings file registers HTTP hooks (`UserPromptSubmit`, `PreToolUse`,
  `PostToolUse`, `Stop`, `Notification`) pointing at a server on `127.0.0.1` with a random port
  and a random token in the path. They drive the session state. Claude Code merges the file with
  the user's own settings.
- **Status line.** The same file sets the status line command to
  `repohive --statusline <url>`; in that mode the binary only forwards the JSON it reads from
  standard input. It reports model, effort, context use and cost.
- **Transcripts** are read from `<CLAUDE_CONFIG_DIR or ~/.claude>/projects/<encoded path>/`,
  where the encoded path replaces every character other than an ASCII letter or digit with
  `-`. They are read incrementally (they only grow) for titles (`custom-title` before
  `ai-title`), the first user message and the files edited by edit tools, including
  `<id>/subagents/*.jsonl`. The plan of a session (plan mode) is the file the transcript
  names last in `planFilePath`, or else `plans/<slug>.md` in the Claude Code folder, with the
  `slug` every record carries; only Markdown files up to 1 MB are read. It is read again
  with each refresh of the side panel and after `ExitPlanMode`. The plan panel draws it as
  one `StyledText`, so that a selection runs across all of it (Slint selects within one
  element). That element draws inline Markdown and paragraphs but not headings, code blocks
  or tables, so `desktop/src/plan.rs` splits the plan into blocks with pulldown-cmark and
  writes each as paragraphs it can draw: a heading bold in the accent, a code span per line
  of code. When the text changes, the blocks are compared with the version before (longest
  common subsequence) to mark what was added and removed; when less than half of the text
  stayed, it is a new plan (plan mode again writes the same file) and nothing is marked.
  The versions live only in the window.
- When Claude Code switches a session to a new ID (`/clear`, a fork), the hook payload carries
  the new ID and the tree item follows it.

## Remote workspaces

See [remote.md](remote.md) for what the user sees and the security measures. In code:

- `infrastructure::remote::ssh` builds the `ssh` command lines, installs the agent
  (probe, upload, SHA-256 check) and returns the command that connects. A server is probed
  in `sh` first and in Windows PowerShell (`-EncodedCommand`, which cmd.exe and PowerShell
  pass on unchanged) when that fails; uploads to Windows travel as base64 lines.
- `agent::ipc` is the local channel between the agent's processes: a Unix socket checked
  with `SO_PEERCRED`, or on Windows a `127.0.0.1` TCP port with a token for each side,
  written to a file in `%LOCALAPPDATA%`.
- `infrastructure::remote::client::RemoteClient` speaks the protocol: requests with callbacks
  run on its reader thread, so that an attach registers its mirror before the snapshot
  arrives; events go to a handler.
- `infrastructure::terminal::Terminal::mirror` is a terminal whose screen is fed by the
  agent (`restore` with a snapshot, then `feed` with output) and whose input goes back to it.
  Answers to terminal queries come only from the agent's emulator.
- `infrastructure::snapshot` turns an emulator's grid and modes into bytes and back.
- `desktop::host::Host` is what a workspace window asks for the overview, diffs, commits,
  transcripts and titles: computed here for a local workspace, by the agent for a remote one.
- The shells below the session share a second `TerminalView` in the window, which shows the
  chosen tab. Locally each is a `Terminal` started with `StartSpec { shell: true }` (the
  user's login shell); remotely the agent starts it on `StartShell` under the key
  `shell-<workspace>-<number>` and the window mirrors it like a session.
- `desktop::remote` keeps one connection per host, routes agent events to windows and
  reconnects.
- `agent::daemon` owns terminals and clients. Each client has a bounded queue; a client that
  falls behind gets a fresh snapshot instead of the output it missed.
- `agent::workspaces` keeps session trees and states (`domain::tracker`, shared with local
  workspaces) and answers git and transcript requests on threads of their own.
- **Pasted files** (Ctrl+V with files copied in a file manager): a local session gets their
  paths. For a remote one the app sends them in 1 MB pieces (`UploadBegin`, `UploadChunk`,
  `UploadEnd`, the frame limit being 16 MB); `agent::uploads` writes them, only into a
  workspace the connection opened and only as much as announced, through
  `infrastructure::pastes`: `.repohive/pastes/<id>/<name>`, a `.gitignore` of `*` in
  `.repohive`, no link followed. Each paste carries an `.unsent` mark with its session key
  until that session's `UserPromptSubmit` hook: a prompt with its path removes the mark, one
  without removes the paste. Once a minute the agent removes unsent pastes older than an
  hour and sent ones older than a week.

## Attention

`desktop::attention` turns state changes into signals for the user. A session that finished
while the user looked elsewhere, or waits for a question or permission, gets a desktop
notification (`notify-rust`; clicking it shows the session) unless its terminal is in front of
the user, and its window asks for attention (X11 urgency hint, Windows taskbar flash). The
number of such sessions goes to the launcher icon through the Unity launcher API (a D-Bus signal
for `application://repohive.desktop`) and to an overlay icon on the Windows taskbar.

## Git

`infrastructure::git::run` is the only place that starts git. It refuses any subcommand except
`status`, `diff`, `rev-parse` and `log`, passes arguments as an array (paths contain `#` and
spaces), and sets `GIT_OPTIONAL_LOCKS=0`.

- **Scan:** every folder with `.git` down to the configured depth, also inside repositories
  (submodules). `.git` as a folder is a repository; as a file pointing into `/modules/` a
  submodule, otherwise a worktree. Symbolic links are not followed.
- **Status:** `status --porcelain=v2 --branch --untracked-files=all -z`, parsed in
  `domain::git::status`. Untracked entries that are themselves scanned repositories are left
  out, so a root repository never lists nested ones as changes. At most 8 processes run at once.
- **Diff** against HEAD (`diff -M HEAD -- [orig] path`, `--cached` before the first commit,
  `--submodule=log` for submodules); untracked and ignored files are shown whole. Large and
  binary files are only described; diffs are cut at 400 kB.
- **Lines added and removed:** `diff -M --numstat -z HEAD` (`--cached` before the first
  commit) for repositories with tracked changes, parsed in `domain::git::diff`; new files are
  counted directly (at most 300 per repository, text files up to 400 kB). Binary files,
  folders and submodules get no count.
- **Log:** the last 100 commits of HEAD and its upstream; commits only local or only on the
  server are marked. `domain::git::graph` lays out at most 8 lanes.

## Ownership of changes

A changed file belongs to the sessions whose transcripts record an edit of it; an untracked
folder or a submodule belongs to sessions that edited something inside. Changes without a
record are attributed to sessions that were working when the file was last modified
(`domain::workspans`, kept in memory) and shown as "likely". A deleted file has no
modification time; the time its folder changed stands in for it.

## Data

```
<config>/config.json                         settings and known workspaces
<config>/workspaces/<id>/sessions.json       session tree and names of hidden sessions
<config>/workspaces/<id>/settings/<key>.json Claude Code settings of one session
<config>/logs/repohive.log                   log (info and above), repohive.old.log before it
<config>/logs/crash-<time>.txt               a crash with its backtrace (panic hook)
<config>/logs/diagnostics-<time>.txt         reports saved in Settings › About
```

`<config>` is `~/.config/repohive` (`%APPDATA%\repohive`), or `REPOHIVE_CONFIG_DIR`. Files are
written atomically (temporary file and rename).

## Translations

Texts in `.slint` files use `@tr()` without a context, so one text has one translation. The
`.po` files in `crates/desktop/lang` are bundled at build time; the language follows the system
or the setting and switches at run time. Messages that Rust produces are passed to the UI as
codes and turned into text by the `Texts` global.
