# RepoHive

A desktop workbench for running several [Claude Code](https://code.claude.com/docs) sessions
over one workspace that holds many git repositories.

RepoHive is built for the "agent workspace" layout: a folder you start `claude` from, with
dozens of nested repositories, submodules and worktrees, where one task often changes several
repositories at once. It works just as well with a single repository or a folder without git.

> RepoHive is an independent project for use with Claude Code. It is not affiliated with or
> endorsed by Anthropic.

![Sessions with their states, a terminal and the files the session changed](docs/screenshots/sessions.png)

## What it does

- **Your own session tree.** Keep the sessions you are working on as a plan: create, rename
  (F2), reorder (drag or Alt+↑/↓) and remove them. Nothing is added on its own and nothing
  starts on its own after a restart; a session starts (or resumes) when you select it.
- **A real terminal per session.** Each session is a pseudo-terminal running `claude` in the
  workspace folder, with colors, mouse support, 10 000 lines of history and a terminal renderer
  of its own. Switching sessions never loses output. Ctrl+Shift+F finds text in the output and
  its history; Ctrl+= / Ctrl+− (or Ctrl+wheel) change the font size.
- **Paste files for Claude.** Copy files in your file manager and press Ctrl+V in a session:
  their paths are typed for Claude. On a remote workspace, where Claude cannot reach your
  files, they are sent to the server first, into the workspace under `.repohive/pastes/`
  (which ignores itself in git), so Claude reads them inside the project. A pasted file stays
  a week if the prompt you send carries its path; delete the path and send something else, and
  the file goes (unsent ones go after an hour). Up to 20 files, 25 MB each and 100 MB together;
  folders are not sent.
- **Shells next to Claude.** Ctrl+Shift+T (or Ctrl+`) opens a terminal with your shell in the
  workspace folder below the session, for the odd `npm install` or `ls`; + adds more shells as
  tabs. On a remote workspace they run on the server and keep running when the connection
  drops.
- **Session state** from Claude Code hooks: not started, ready, waiting for you, working,
  finished in background, ended. States differ by shape and text, not only by color. The tree
  shows how long each session has been working, waiting or idle. The
  terminal header shows the session ID (a click copies it), model, effort, context use (with a
  warning from 80 %) and cost.
- **Notifications.** A desktop notification when a session finishes while you look elsewhere or
  waits for you (a click shows it). The number of waiting sessions appears on the app icon in
  docks that support it (GNOME docks, KDE Plasma) and as a dot on the Windows taskbar; on X11
  and Windows the window button also asks for attention. Can be turned off in Settings.
- **Quick switcher.** Ctrl+Shift+K lists the sessions of every open workspace, those waiting
  for you first; type part of a name and press Enter to go there.
- **Settings as a page** of the window (Ctrl+, or the Settings button, also on the start
  screen): sections with a search, every change saved at once and a Default button next to
  everything that differs from it. Every shortcut below marked as configurable can get other
  keys (up to two per action) or none. The accent color follows the system unless you pick
  another one.
- **Windows remember their size** per workspace. Closing a window while local sessions still
  work asks first.
- **Hidden sessions.** Conversations of the workspace that are not in the tree, including
  those started outside RepoHive, searchable by name and first message. Choosing one returns it
  to the tree and resumes it.
- **Read-only git overview** of every repository in the workspace: branch or detached commit,
  ahead/behind, the number of changes and lines added and removed, grouped by top-level
  folder; click a repository to see its changed files and a file to see its diff against HEAD.
  A search field filters repositories and changed files by path. Esc returns to the sessions.
- **Which session changed what.** Files edited by a session (its `Edit`, `Write`,
  `MultiEdit` and `NotebookEdit` tool calls, including subagents) are attributed to it.
  Changes without such a record (shell commands, generators) are attributed by time and marked
  "likely". A side panel next to the terminal shows the files that session changed, created or
  deleted as a tree per repository with lines added and removed; clicking a file opens its
  diff on the git overview. The panel also shows the recent commits of a repository with a
  branch graph (HEAD by default, any local or remote branch on request; repositories can be
  searched by name or path). Its tabs count the session's files and the commits to push.
- **The session's plan.** When a session has a plan (plan mode), the Changes / Plan
  switch in its header shows all of it in the panel next to the terminal, not only the part Claude Code fits into the
  terminal, so you can read it while you write to Claude. It is formatted (headings, lists,
  code, tables) or shown as the original Markdown; select any part of it, across paragraphs,
  and copy it (Ctrl+C, Ctrl+Shift+C or the right-click menu), copy it all or save it as a
  file. When Claude changes the plan, the panel follows: added and changed parts are marked
  green, removed ones red and crossed out, and Plan shows a dot while the plan is not
  shown. A new plan in the same session (it replaces the file) shows as new, unmarked.
  Also on a remote workspace.
- **Workspaces on other computers.** Connect to a Linux or Windows server over SSH (your
  `~/.ssh/config`, keys and ssh-agent apply), choose a folder there and work as if it were
  local: Claude Code and git run on the server. Sessions keep running when the connection
  drops, and you can reconnect from another computer. The server needs no root, no open port
  and no internet access; RepoHive installs a small agent there itself. See
  [docs/remote.md](docs/remote.md).
- **Start screen** with your workspaces: how many sessions of each wait for you, work or have
  finished, when it was last opened and, for a remote workspace, its server.
- **Updates and diagnostics.** RepoHive checks for new signed versions and installs them from
  Settings › Updates; a ↑ on Settings shows that one is available. Settings › About saves a
  diagnostic report to attach to a bug report.
- One window per workspace, colored so you can tell windows apart. English and Czech UI.

### Screenshots

| Git overview | Commits of a repository |
|---|---|
| ![Git overview with a diff](docs/screenshots/git-overview.png) | ![Commits with the branch graph](docs/screenshots/commits.png) |
| **The session's plan next to its terminal** | **A terminal in the workspace below the session** |
| ![A plan formatted next to the session's terminal](docs/screenshots/plan.png) | ![A shell below the session with the branch graph of a repository](docs/screenshots/terminal.png) |
| **Settings** | **Start screen** |
| ![Settings with the keyboard shortcuts](docs/screenshots/settings.png) | ![List of workspaces with the states of their sessions](docs/screenshots/home.png) |

The screenshots use `scripts/fake-claude.sh` in place of Claude Code and a made-up workspace;
`scripts/screenshots.sh` takes them again.

### Rules it keeps

- **Git is never changed.** Only `status`, `diff`, `rev-parse` and `log` run, always with
  `GIT_OPTIONAL_LOCKS=0`, so refreshing never takes the index lock while agents commit. A test
  guards the list.
- **Nothing is written into the workspace** but the files you paste into a remote session,
  and those only into `.repohive/pastes/`, which ignores itself in git. Hooks and the status line reach Claude
  Code through `claude --settings <file>`, and that file lives in RepoHive's own data folder.
- **Transcripts are only read.**

## Requirements

- Linux (X11 or Wayland) or Windows (macOS should work but is untested).
- `git` and Claude Code (`claude`) on the PATH of your login shell. The session command can be
  changed in Settings, for example to a wrapper.
- To build: Rust (edition 2024) and, on Linux, the usual Slint dependencies (fontconfig,
  xkbcommon, a GL driver).

## Build and run

```bash
cargo run -p desktop --release            # opens the list of workspaces
cargo run -p desktop --release -- ~/work   # opens a workspace directly
```

Data lives in `~/.config/repohive` (`%APPDATA%\repohive` on Windows). Set
`REPOHIVE_CONFIG_DIR` to use another folder, for example while trying things out.

### Trying it without Claude Code

```bash
scripts/make-test-workspace.sh /tmp/rh-test       # made-up multi-repo workspace
REPOHIVE_CONFIG_DIR=/tmp/rh-config cargo run -p desktop -- /tmp/rh-test
```

Then set `scripts/fake-claude.sh` (full path) as the session command in Settings. It prints
its arguments and calls the hooks and the status line; type `ask` to simulate a permission
prompt, `edit <path>` to simulate an edit and `exit` to end it.

## Keyboard

| Keys | Where | Action |
|---|---|---|
| click | session tree | select a session (the tree keeps the keyboard) |
| ↑ / ↓ | session tree | select a session |
| Enter | session tree | go to its terminal |
| right click | session tree | menu: open, rename, move, copy session ID, remove |
| right click | changed file | menu: show in git overview, open, open its folder, copy path |
| F2 | session tree | rename |
| Delete | session tree | remove (asks while it runs) |
| Alt+↑ / Alt+↓ | session tree | move |
| Ctrl+Shift+↑ / ↓ \* | anywhere | previous / next session |
| Ctrl+Shift+N \* | anywhere | new session |
| Ctrl+, \* | anywhere | settings (again: back) |
| Ctrl+Shift+C / V \* | terminal | copy / paste |
| Ctrl+V | session terminal | files copied in a file manager: paste their paths (on a remote workspace, sent to the server first); an image on a remote workspace: paste it (in a local session on Windows it reaches Claude Code as Alt+V, its image key there) |
| Ctrl+Shift+G \* | anywhere | git overview filtered to this session (again: back) |
| Ctrl+Shift+E \* | anywhere | move the keyboard to the session's changed files |
| Ctrl+Shift+K \* | anywhere | quick switcher: go to a session in any open workspace |
| Ctrl+Shift+F \* | terminal | find in the output (Enter older, Shift+Enter newer, Esc close) |
| Shift+PageUp / PageDown \* | terminal | page through the history |
| Ctrl+= / Ctrl+− / Ctrl+0 \*, Ctrl+wheel | anywhere | font size: larger, smaller, default |
| ↑ / ↓, ← / →, Enter | changed files | move, fold or unfold, open (on the git overview the diff follows) |
| Esc | changed files in the panel | back to the terminal |
| Esc | dialog | close it |
| Esc | git overview, settings | back to the sessions |
| Shift+Enter | terminal | new line in the Claude Code prompt |
| Ctrl+Shift+T or Ctrl+` \* | anywhere | open the shell terminal, move to it, or hide it |
| ↑ / ↓ | shell splitter | resize the shell terminal |
| click | terminal | open a link (plain addresses and OSC 8 links) |

\* Configurable in Settings › Keyboard; the configuration stores only the keys that differ
from these defaults. A shortcut needs Ctrl, Alt or Super (F1–F12 also work alone), and the
page warns when a key would be taken from programs in the terminal. Ctrl+C always goes to the
terminal.

## Development

Contributions are welcome; see [CONTRIBUTING.md](CONTRIBUTING.md).

```bash
scripts/ci.sh             # formatting, clippy, tests, translation coverage
scripts/ci.sh --windows   # also clippy for Windows (needs mingw-w64)
```

The architecture is described in [docs/architecture.md](docs/architecture.md).

### Translations

UI texts live in the `.slint` files inside `@tr(...)`. Translations are gettext files in
`crates/desktop/lang/<language>/LC_MESSAGES/desktop.po`, bundled into the binary at build time.
`python3 -I scripts/extract-strings.py` prints a template with every string;
`scripts/check-translations.py` lists strings a translation is missing.

## Packages and updates

```bash
scripts/package.sh            # .deb, pacman, AppImage, Windows zip and installer into dist/<version>/
```

Needs `cargo-deb`, `zstd` for the pacman package (built by `scripts/build_pacman.py`, no
makepkg needed), optionally `appimagetool`, and `mingw-w64` with `nsis` for Windows.

```bash
sudo apt install ./repohive_<version>-1_amd64.deb          # Debian, Ubuntu, Mint
sudo pacman -U repohive-<version>-1-x86_64.pkg.tar.zst     # Arch, CachyOS, Manjaro
```

RepoHive updates itself from the releases on GitHub by default. It downloads `latest.json`,
checks its Ed25519 signature against the key built into the app, downloads the package for the
system, checks its SHA-256 and installs it (`pkexec apt-get install` on Debian/Ubuntu,
`pkexec pacman -U` on Arch, the NSIS installer on Windows). Settings › Updates can switch to
an own update server instead (nginx in Docker, `packaging/update-server`, port 8099, for
example reachable only through a VPN) or turn updates off.
When a new version is found, Settings in the top bar (and on the start screen) shows a ↑
badge, and a desktop notification (once per version while the app runs, unless notifications
are off) leads to
Settings › Updates.

One-time setup of the signing key (the private key stays in `~/.config/repohive-release/`,
back it up):

```bash
cargo run -p release-tool -- keygen
```

Releasing a version:

```bash
scripts/release.sh 0.2.0 "What is new"
```

The script sets the version, runs the checks, commits, tags and pushes. GitHub Actions builds
the packages and creates the release; the script waits for it, signs `latest.json` for those
packages and attaches it to the release, and publishes the same packages on the own update
server. `--no-server` skips the server, `--local` builds everything locally for the server only.

## Troubleshooting

RepoHive logs to `<config>/logs/repohive.log` (moved to `repohive.old.log` above 2 MB); a crash
writes `crash-<time>.txt` with a backtrace next to it. Settings › About › Save diagnostic report
writes `diagnostics-<time>.txt` with the version, the system, the settings, the open
workspaces, the newest crash and the end of the log, for attaching to an issue; check it
before sharing, as it holds folder paths. `REPOHIVE_LOG=debug` logs more, to the terminal and
the file.

## Known limitations

- When two sessions edit the same file, its diff is shared.
- Attribution by time is a guess and is kept in memory until the app restarts.
- The server state in the commit graph is as of the last `git fetch`; RepoHive never fetches.
- Ignored files are listed only when turned on in Settings; files matching the exclude patterns
  are never listed, but check the patterns if your workspace holds decrypted secrets.

## License

RepoHive is licensed under MIT, see [LICENSE](LICENSE). The libraries built into it and their
licenses are listed in [docs/THIRD-PARTY-LICENSES.html](docs/THIRD-PARTY-LICENSES.html)
(regenerate it with `scripts/licenses.sh` after changing dependencies); the packages include it.

The user interface is made with [Slint](https://slint.dev), used under the Slint Royalty-free
Desktop, Mobile, and Web Applications License. The app shows the Slint attribution in
Settings › About.

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png)](https://slint.dev)
