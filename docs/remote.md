# Workspaces on other computers

RepoHive can open a folder on another computer over SSH, the way VS Code Remote-SSH does.
Claude Code, git and the transcripts stay on that computer; RepoHive shows them. Sessions
keep running when the connection drops or the laptop sleeps, and you can reconnect from
another computer.

## Connecting

1. On the home window choose **Connect to server…**.
2. Enter a host: a name from `~/.ssh/config`, `user@server` or `server:2222`. Hosts from
   your SSH configuration are offered as buttons.
3. RepoHive installs its agent on the server (first time, or after an update), starts it and
   lists your home folder there. Choose a folder and **Open this folder**.

The workspace opens in its own window and appears on the home window as
`ssh://host/path`; clicking it later reconnects.

Requirements on the server:

- Linux on x86_64 or ARM64, or Windows 10/11 or Windows Server on x86_64 with the OpenSSH
  server (see [Windows servers](#windows-servers)). macOS servers are planned.
- `git`, and Claude Code (`claude`) on the PATH of your login shell, logged in once
  (`claude` then `/login`; the login link opens in your local browser when you click it in
  the terminal).
- Nothing else: no root or administrator rights, no internet access, no open ports. The
  agent is a single binary of a few megabytes.

## How it works

```
 RepoHive (your computer)                     server (your user)
 ┌───────────────────────┐   ssh -T host     ┌──────────────────────────────┐
 │ workspace window      │ repohive-agent    │ repohive-agent connect       │
 │  terminal mirrors     │◄══ stdio ═══════► │   passes bytes to the socket │
 │  git overview, tree   │  framed protocol  │          │ Unix socket 0600  │
 └───────────────────────┘                   │          ▼                   │
                                             │ repohive-agent daemon        │
                                             │  terminals (PTY + emulator)  │
                                             │  session state from hooks    │
                                             │  git, transcripts            │
                                             └──────────────────────────────┘
```

- RepoHive runs the system `ssh` client, so your `~/.ssh/config`, keys, `ssh-agent`,
  `ProxyJump` and `known_hosts` apply. One connection per host is shared by all windows.
- The agent is installed in `~/.local/share/repohive-agent/<version>-<os>-<arch>/` and
  checked by SHA-256 on every connection; it is uploaded only when missing or different.
- `repohive-agent connect` starts the **daemon** if none runs. The daemon owns the
  terminals, so they outlive the connection. It ends after 30 minutes without terminals
  and clients.
- When the connection drops, the windows say so and RepoHive reconnects after 2, 4, 8 … 60
  seconds. On reconnecting, each terminal gets a snapshot of its screen and continues
  from there.
- The session tree and session states are kept by the agent
  (`~/.local/state/repohive-agent/<host name>/`), so another computer sees the same.

## Windows servers

A Windows computer works as a server through the OpenSSH server that comes with Windows
(Settings › System › Optional features › OpenSSH Server, then start the `sshd` service).
Its default shell may stay cmd.exe or be PowerShell: RepoHive asks the server what it is and
talks to it in Windows PowerShell, which every Windows has.

- The agent is installed in `%LOCALAPPDATA%\repohive-agent\<version>-Windows-<arch>\` and
  keeps its state in `%LOCALAPPDATA%\repohive-agent\<computer name>\`. A running agent
  being replaced by a new one is moved aside and removed at the next upload.
- Claude Code is found on the PATH or where its installer puts it
  (`%USERPROFILE%\.local\bin`). Its hooks and status line run in Git Bash when Git for
  Windows is installed, otherwise in PowerShell; both work.
- Git for Windows is needed for the git overview and the changed files, as on Linux.
- The shell below the session is PowerShell 7 when installed, otherwise Windows PowerShell.
- Windows' OpenSSH ends the programs of a connection when it closes. The agent starts its
  daemon outside of that, so sessions keep running; where a policy forbids it, the agent log
  says so and sessions end with the connection.
- The folder browser lists the drives above a drive root, and paths are shown the Windows
  way (`ssh://host/C:\Users\me\project`).

## The shell

Ctrl+Shift+T opens a terminal below the session with your login shell in the workspace
folder; + adds more shells as tabs. On a remote workspace it runs on the server under the agent, like the sessions: a
long `apt install` finishes while you are disconnected, and the terminal shows it when you
come back.

## Pasting images and files

Claude Code pastes an image with Ctrl+V by reading the clipboard of the computer it runs on,
which for a remote workspace is the server. So in a remote terminal RepoHive handles Ctrl+V
itself: an image in your clipboard is sent to the agent, which keeps it for three days in its
private folder (`…/repohive-agent/<host>/pastes/`), and its path is pasted for Claude Code to
attach. Without an image in the clipboard, Ctrl+V reaches Claude Code as usual.

Files copied in your file manager cannot be read on the server either. RepoHive sends each to
the agent in pieces of 1 MB, the agent keeps it in the workspace under
`.repohive/pastes/<id>/<name>` (with a `.gitignore` of `*` in `.repohive`), and its path,
relative to the workspace, is typed for Claude Code. The agent takes uploads only into a
workspace the same connection opened, only as many bytes as announced and at most 25 MB a
file; it never follows a link at `.repohive`. A paste belongs to the session it went into:
when that session submits a prompt (the `UserPromptSubmit` hook carries its text), a paste
whose path is in it stays for a week and one that is not is removed. Unsent pastes go after
an hour, unfinished uploads after an hour or when the connection ends. (In a local session
Ctrl+V types the files' own paths and copies nothing.)

## Security

- **SSH is the only transport.** The agent never accepts connections from the network. Its socket is
  in a folder only your user can enter (0700, socket 0600), and the daemon refuses
  connections from other users (`SO_PEERCRED`). Hooks of the sessions reach the agent
  through that socket too. On Windows the daemon listens on a random port of `127.0.0.1`
  (not reachable from the network); the port and two random tokens are in a file
  in your `%LOCALAPPDATA%`, which other users cannot read. A client proves itself with one
  token before the daemon says anything, and the daemon proves itself with the other.
- **Host keys are never skipped.** An unknown key is shown in a dialog for you to accept or
  refuse; RepoHive never passes `StrictHostKeyChecking=no`. Agent and X11 forwarding are
  turned off for its connections, so a root user on the server cannot use your local
  ssh-agent.
- **Passwords are not stored.** Keys and `ssh-agent` are recommended. If ssh asks for a
  password, passphrase or code, RepoHive shows the question in a small window (text from
  the server is marked as such) and passes the answer to ssh only.
- **The agent can do little.** It runs git only with `status`, `diff`, `rev-parse` and
  `log` inside open workspaces, starts only Claude Code with the session command from your
  settings and your login shell for the terminal below the session, and reads folders,
  transcripts and the plans they name (Markdown files up to 1 MB). There is no request to run a command. Into a
  workspace it writes only the files you paste, under `.repohive/pastes` in a folder and
  a name it makes safe; everything else it writes is its own (session trees, settings,
  pasted PNG images under a name it picks), in folders only your user can open.
- **What comes from the server is treated as untrusted.** Links in the terminal open only
  as `http` or `https`, programs can put text on the clipboard but not read it, and
  notification text is escaped.

If `systemd-logind` on the server ends a user's processes at logout
(`KillUserProcesses=yes`), sessions end with the connection; `loginctl enable-linger` keeps
them running.

## Limits

- Servers: Linux x86_64 and ARM64, Windows x86_64 (Windows 11 on ARM runs the x86_64 agent through its emulation; tested on Windows 11 x86_64).
- The session command and its arguments come from Settings and are the same for every
  host.
- A terminal shown on two computers at once takes the size of the one that last resized it.
- On a Windows computer as the client, ssh cannot share one connection between its steps
  (no `ControlMaster`), so with password login connecting asks for the password more than
  once. Keys or `ssh-agent` avoid that.
