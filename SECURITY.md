# Security

## Reporting a vulnerability

Please report security problems privately through GitHub:
**Security → Report a vulnerability** on the repository page. Do not open a public issue.
You will get an answer within a week.

## What RepoHive protects

RepoHive runs Claude Code sessions in terminals and reads git repositories and Claude Code
transcripts. It is built so that:

- **Git is never changed.** Only `status`, `diff`, `rev-parse` and `log` run, with
  `GIT_OPTIONAL_LOCKS=0`; a test enforces the list.
- **Nothing is written into workspaces.** Hooks reach Claude Code through a settings file in
  the app's own data folder.
- **Local hooks** go to an HTTP server on `127.0.0.1` with a random port and a random token
  in the path.
- **Updates** are signed (Ed25519) and every package is checked by SHA-256 before it is
  installed.
- **Terminal output is untrusted**: only `http(s)` links open, programs cannot read the
  clipboard, notification text is escaped.

## Remote workspaces

Workspaces on other computers are reached over the system's OpenSSH client; see
[docs/remote.md](docs/remote.md#security). In short:

| Threat | Measure |
|---|---|
| Other users on a shared server | The agent listens on no network port; its socket is in a 0700 folder, 0600, and peers with another user ID are refused. Hooks use the same socket. On Windows it listens on `127.0.0.1` only and both sides prove themselves with random tokens kept in the user's `%LOCALAPPDATA%`. |
| A compromised server attacking your computer | Agent and X11 forwarding are off; links open only as `http(s)`; the clipboard cannot be read; text from the server is never run or interpreted as markup; protocol frames are size-limited and versioned. |
| A machine in the middle | Host keys are checked as configured in SSH; unknown keys need your confirmation. |
| A tampered or broken agent upload | The agent ships inside the signed packages and is checked by SHA-256 after upload; on Linux its folders must belong to the user and not be writable by others; on Windows they are in the user's `%LOCALAPPDATA%`, which other users cannot open. |
| Leaked passwords | None are stored; ssh asks through a dialog and only ssh gets the answer. |

The agent can only do what RepoHive needs: read-only git inside open workspaces, start Claude
Code with the session command and your login shell in the workspace folder, read folders,
transcripts and the plans they name (Markdown files up to 1 MB), and keep pasted images (PNG only, at most
10 MB, under a name it picks) in its private folder. The one thing it writes into a workspace is a
file you paste: only under `.repohive/pastes` of a workspace the connection opened, at most 25 MB,
in a folder and under a name it makes safe, never through a link. It has no request to run
arbitrary commands or write anywhere else. Anyone with SSH access to your account has a shell anyway; these limits keep
mistakes in the app from changing anything.
