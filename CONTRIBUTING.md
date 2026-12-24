# Contributing

Thanks for looking into RepoHive. Issues and pull requests are welcome.

## Building

```bash
cargo run -p desktop                     # list of workspaces
cargo run -p desktop -- /path/to/folder  # open a workspace directly
```

On Linux the build needs fontconfig and xkbcommon headers
(`libfontconfig1-dev libxkbcommon-dev pkg-config` on Debian/Ubuntu).

To try the app without Claude Code, make a test workspace with
`scripts/make-test-workspace.sh /tmp/rh-test`, run with
`REPOHIVE_CONFIG_DIR=/tmp/rh-config` and set `scripts/fake-claude.sh` (full path) as the
session command in Settings. On Windows the same works with
`powershell -NoProfile -ExecutionPolicy Bypass -File <full path>\scripts\fake-claude.ps1`.

## Before a pull request

```bash
scripts/ci.sh             # formatting, clippy, tests, translations
scripts/ci.sh --windows   # also clippy for Windows (needs mingw-w64)
```

CI also runs the tests on a Windows runner. To run them yourself on a Windows computer
reachable over SSH (OpenSSH Server and Git for Windows installed):

```bash
scripts/windows-tests.sh [-F ssh_config] HOST [test name filter]
scripts/windows-tests.sh --stage DIR    # only build them; run DIR\run.ps1 on Windows
```

The real SSH round trip (installing the agent, connecting, reattaching) is tested by
`crates/infrastructure/tests/remote_ssh.rs` against a Linux or Windows server named in
`REPOHIVE_SSH_TEST`; see the comment at its top.

## Rules the code keeps

- Git is only read: `infrastructure::git::run` is the only place that starts git and it
  allows `status`, `diff`, `rev-parse` and `log` only. Do not add other subcommands.
- Nothing is written into a workspace; the app's data lives in its own folder.
- Claude Code transcripts are only read.
- User-visible texts in `.slint` files go through `@tr()`. Add the Czech translation to
  `crates/desktop/lang/cs/LC_MESSAGES/desktop.po`; `scripts/check-translations.py` lists
  missing ones. Messages from Rust reach the UI as codes and become text in the `Texts`
  global.
- Code, comments and commit messages are in English. Comments explain why, not what.
- After adding or updating dependencies run `scripts/licenses.sh` and commit
  `docs/THIRD-PARTY-LICENSES.html`. Dependencies must have a license listed in `about.toml`;
  GPL is not accepted because Slint is used under its royalty-free license.

See [docs/architecture.md](docs/architecture.md) for how the pieces fit together.
