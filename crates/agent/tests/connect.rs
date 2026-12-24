//! The agent through its real entry point, `repohive-agent connect`.
//!
//! By default the agent runs locally with a private state folder. With
//! `REPOHIVE_AGENT_SSH` set (for example `ssh -F cfg host ./repohive-agent`)
//! the same test goes through SSH to an agent on another computer.
//!
//! On Windows the tests also run where they are built for it and copied to
//! (see `scripts/windows-tests.sh`): `REPOHIVE_AGENT_EXE` and
//! `REPOHIVE_FAKE_CLAUDE` then name the agent and `fake-claude.ps1` there.

use std::collections::HashMap;
use std::io::{BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use infrastructure::snapshot::ScreenSnapshot;
use infrastructure::terminal::GridSize;
use infrastructure::terminal::alacritty_terminal::event::VoidListener;
use infrastructure::terminal::alacritty_terminal::grid::Dimensions;
use infrastructure::terminal::alacritty_terminal::index::{Column, Line};
use infrastructure::terminal::alacritty_terminal::term::{Config, Term};
use infrastructure::terminal::alacritty_terminal::vte::ansi::Processor;
use protocol::{
    AgentMessage, ClientMessage, Frame, PROTOCOL_VERSION, Request, Response, read_frame,
    read_handshake, shell_key, write_frame,
};

type Mirror = Term<VoidListener>;

struct Connection {
    child: Child,
    input: ChildStdin,
    frames: Receiver<Frame>,
    paused: Arc<AtomicBool>,
    next_id: u64,
    mirrors: HashMap<u32, Mirror>,
    parsers: HashMap<u32, Processor>,
    skipped: String,
    events: Vec<protocol::Event>,
}

fn state_dir(test: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("rh-agent-it-{test}-{}", std::process::id()))
}

/// The agent under test.
fn agent_exe() -> String {
    std::env::var("REPOHIVE_AGENT_EXE")
        .unwrap_or_else(|_| env!("CARGO_BIN_EXE_repohive-agent").to_owned())
}

/// The variable that moves the agent's state folder.
const STATE_VARIABLE: &str = if cfg!(windows) {
    "LOCALAPPDATA"
} else {
    "XDG_STATE_HOME"
};

/// The fake claude, as a session command.
fn fake_claude() -> String {
    if cfg!(windows) {
        let script = std::env::var("REPOHIVE_FAKE_CLAUDE").unwrap_or_else(|_| {
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/fake-claude.ps1").to_owned()
        });
        format!("powershell -NoProfile -ExecutionPolicy Bypass -File \"{script}\"")
    } else {
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/fake-claude.sh").to_owned()
    }
}

/// Ends the daemon of a test's state folder and removes the folder, also
/// when the test fails.
struct Cleanup(std::path::PathBuf);

impl Drop for Cleanup {
    fn drop(&mut self) {
        // On Windows the lock file is locked; the daemon names itself in
        // agent.pid.
        let name = if cfg!(windows) {
            "agent.pid"
        } else {
            "agent.lock"
        };
        let files = std::fs::read_dir(self.0.join("repohive-agent"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path().join(name));
        for file in files {
            if let Some(pid) = std::fs::read_to_string(file)
                .ok()
                .and_then(|text| text.trim().parse::<i32>().ok())
            {
                let _ = if cfg!(windows) {
                    Command::new("taskkill")
                        .args(["/F", "/T", "/PID", &pid.to_string()])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                } else {
                    Command::new("kill").arg(pid.to_string()).status()
                };
            }
        }
        if std::env::var_os("REPOHIVE_KEEP_STATE").is_some() {
            eprintln!("kept {}", self.0.display());
            return;
        }
        // Windows lets go of the files of ended processes a moment later.
        for _ in 0..20 {
            if std::fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

impl Connection {
    fn open(banner: bool, state: &std::path::Path, env: &[(&str, &str)]) -> Connection {
        let nonce = format!("n{}", std::process::id());
        let mut command = match std::env::var("REPOHIVE_AGENT_SSH") {
            Ok(remote) => {
                let mut words = remote.split_whitespace();
                let mut command = Command::new(words.next().expect("a command"));
                let rest: Vec<&str> = words.collect();
                let (agent, ssh_args) = rest.split_last().expect("the agent path last");
                command.args(ssh_args);
                command.arg(format!("{agent} connect --nonce {nonce}"));
                command
            }
            Err(_) if cfg!(windows) => {
                let mut command = Command::new(agent_exe());
                command
                    .args(["connect", "--nonce", &nonce])
                    .env(STATE_VARIABLE, state)
                    .envs(env.iter().copied());
                command
            }
            Err(_) => {
                let agent = agent_exe();
                let mut command = Command::new("sh");
                let echo = if banner {
                    "echo 'Welcome!'; echo 'MOTD'; "
                } else {
                    ""
                };
                command
                    .arg("-c")
                    .arg(format!("{echo}exec '{agent}' connect --nonce {nonce}"))
                    .env(STATE_VARIABLE, state)
                    .envs(env.iter().copied());
                command
            }
        };
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("connect starts");
        let input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let (handshake, skipped) = read_handshake(&mut output, &nonce).expect("a handshake");
        assert!(handshake.supports(PROTOCOL_VERSION));
        let (sender, frames) = channel();
        let paused = Arc::new(AtomicBool::new(false));
        let reader_paused = paused.clone();
        std::thread::spawn(move || {
            loop {
                while reader_paused.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(20));
                }
                match read_frame(&mut output) {
                    Ok(Some(frame)) => {
                        if sender.send(frame).is_err() {
                            return;
                        }
                    }
                    _ => return,
                }
            }
        });
        Connection {
            child,
            input,
            frames,
            paused,
            next_id: 1,
            mirrors: HashMap::new(),
            parsers: HashMap::new(),
            skipped,
            events: Vec::new(),
        }
    }

    fn apply(&mut self, frame: Frame) -> Option<AgentMessage> {
        match frame {
            Frame::Control(data) => Some(Frame::parse_control(&data).unwrap()),
            Frame::Snapshot { channel, data } => {
                let snapshot = ScreenSnapshot::from_bytes(&data).unwrap();
                let (cols, rows) = snapshot.size;
                let mut mirror =
                    Term::new(Config::default(), &GridSize { cols, rows }, VoidListener);
                snapshot.apply(&mut mirror);
                self.mirrors.insert(channel, mirror);
                self.parsers.insert(channel, Processor::new());
                None
            }
            Frame::Output { channel, data } => {
                let mirror = self
                    .mirrors
                    .get_mut(&channel)
                    .expect("snapshot before output");
                self.parsers
                    .get_mut(&channel)
                    .unwrap()
                    .advance(mirror, &data);
                None
            }
            Frame::Input { .. } => panic!("the agent sent input"),
        }
    }

    fn request(&mut self, request: Request) -> Result<Response, String> {
        let id = self.next_id;
        self.next_id += 1;
        let message = ClientMessage::Request { id, request };
        write_frame(&mut self.input, &Frame::control(&message)).unwrap();
        self.input.flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let frame = self
                .frames
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("an answer in time");
            match self.apply(frame) {
                Some(AgentMessage::Response {
                    id: answered,
                    result,
                }) if answered == id => return result,
                Some(AgentMessage::Event { event }) => self.events.push(event),
                _ => {}
            }
        }
    }

    fn type_text(&mut self, channel: u32, text: &str) {
        let frame = Frame::Input {
            channel,
            data: text.as_bytes().to_vec(),
        };
        write_frame(&mut self.input, &frame).unwrap();
        self.input.flush().unwrap();
    }

    /// Reads until the mirror of `channel` shows a line ending with `line`.
    fn wait_for_line(&mut self, channel: u32, line: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if self
                .mirrors
                .get(&channel)
                .is_some_and(|mirror| lines(mirror).iter().any(|l| l.trim_end().ends_with(line)))
            {
                return;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match self.frames.recv_timeout(left) {
                Ok(frame) => {
                    if let Some(AgentMessage::Event { event }) = self.apply(frame) {
                        self.events.push(event);
                    }
                    while let Ok(frame) = self.frames.try_recv() {
                        if let Some(AgentMessage::Event { event }) = self.apply(frame) {
                            self.events.push(event);
                        }
                    }
                }
                Err(_) => panic!(
                    "no line {line:?}; screen:\n{}",
                    self.mirrors
                        .get(&channel)
                        .map(|m| lines(m).join("\n"))
                        .unwrap_or_default()
                ),
            }
        }
    }

    /// Reads until an event matches; returns it.
    fn wait_event(
        &mut self,
        what: &str,
        matches: impl Fn(&protocol::Event) -> bool,
    ) -> protocol::Event {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(index) = self.events.iter().position(&matches) {
                return self.events.remove(index);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match self.frames.recv_timeout(left) {
                Ok(frame) => {
                    if let Some(AgentMessage::Event { event }) = self.apply(frame) {
                        self.events.push(event);
                    }
                }
                Err(_) => panic!("no event: {what}; got {:?}", self.events),
            }
        }
    }

    fn close(mut self) {
        drop(self.input);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The lines on the screen (not the history).
fn lines(mirror: &Mirror) -> Vec<String> {
    let grid = mirror.grid();
    (0..=grid.bottommost_line().0)
        .map(|line| {
            let row = &grid[Line(line)];
            (0..grid.columns()).map(|c| row[Column(c)].c).collect()
        })
        .collect()
}

fn attach(connection: &mut Connection, key: &str) -> u32 {
    match connection.request(Request::Attach { key: key.into() }) {
        Ok(Response::Attached { channel }) => channel,
        other => panic!("attach failed: {other:?}"),
    }
}

#[test]
fn terminals_outlive_connections() {
    let state = state_dir("terminals");
    let _ = std::fs::remove_dir_all(&state);
    let _cleanup = Cleanup(state.clone());

    let mut first = Connection::open(true, &state, &[("SHELL", "/bin/sh")]);
    if std::env::var("REPOHIVE_AGENT_SSH").is_err() && cfg!(unix) {
        assert!(
            first.skipped.contains("Welcome!"),
            "banner: {:?}",
            first.skipped
        );
    }
    let Ok(Response::Hello(info)) = first.request(Request::Hello) else {
        panic!("no hello");
    };
    assert_eq!(info.agent_version, env!("CARGO_PKG_VERSION"));

    // A request from a newer client fails alone; the connection stays.
    let unknown = br#"{"type":"request","id":4242,"request":{"type":"from_the_future"}}"#;
    write_frame(&mut first.input, &Frame::Control(unknown.to_vec())).unwrap();
    first.input.flush().unwrap();
    let answer = loop {
        let frame = first.frames.recv_timeout(Duration::from_secs(10)).unwrap();
        if let Some(AgentMessage::Response { id: 4242, result }) = first.apply(frame) {
            break result;
        }
    };
    assert!(answer.is_err());
    assert!(matches!(
        first.request(Request::Hello),
        Ok(Response::Hello(_))
    ));
    let Ok(Response::Dir(home)) = first.request(Request::ListDir { path: "~".into() }) else {
        panic!("no listing");
    };
    let home_path = std::fs::canonicalize(&info.home)
        .map(|p| domain::workspace::plain_path(&p.to_string_lossy()))
        .unwrap_or(info.home.clone());
    assert_eq!(home.path, home_path);

    // The workspace's shell: the user's login shell in the folder.
    let Ok(Response::Workspace(workspace)) = first.request(Request::OpenWorkspace {
        path: info.home.clone(),
    }) else {
        panic!("not opened");
    };
    assert!(workspace.shells.is_empty());
    let key = shell_key(&workspace.id, 1);
    let start = Request::StartShell {
        workspace: workspace.id.clone(),
        shell: 1,
        cols: 60,
        rows: 12,
    };
    assert_eq!(first.request(start.clone()), Ok(Response::Done));
    let channel = attach(&mut first, &key);
    first.type_text(channel, "echo hello-$((40+2))\r");
    first.wait_for_line(channel, "hello-42");

    // Output while nobody is connected must be there after reconnecting.
    first.type_text(channel, "sleep 1; echo away-$((6*7))\r");
    first.wait_for_line(channel, "away-$((6*7))");
    first.close();
    std::thread::sleep(Duration::from_secs(2));

    let mut second = Connection::open(false, &state, &[("SHELL", "/bin/sh")]);
    let Ok(Response::Terminals { terminals }) = second.request(Request::ListTerminals) else {
        panic!("no terminals");
    };
    assert!(terminals.iter().any(|t| t.key == key && t.running));
    let Ok(Response::Workspace(again)) = second.request(Request::OpenWorkspace {
        path: info.home.clone(),
    }) else {
        panic!("not reopened");
    };
    assert_eq!(again.shells, [1]);
    // Starting again leaves the running shell alone.
    assert_eq!(second.request(start), Ok(Response::Done));
    let channel = attach(&mut second, &key);
    second.wait_for_line(channel, "away-42");
    second.wait_for_line(channel, "hello-42");

    // Resizing reaches the mirror through a fresh snapshot.
    let resize = Request::Resize {
        channel,
        cols: 72,
        rows: 15,
    };
    assert_eq!(second.request(resize), Ok(Response::Done));
    let deadline = Instant::now() + Duration::from_secs(10);
    while second
        .mirrors
        .get(&channel)
        .map(|m| (m.columns(), m.screen_lines()))
        != Some((72, 15))
    {
        assert!(Instant::now() < deadline, "the mirror kept its size");
        if let Ok(frame) = second.frames.recv_timeout(Duration::from_millis(200)) {
            second.apply(frame);
        }
    }
    second.wait_for_line(channel, "hello-42");

    // A client that stops reading falls behind and catches up through a
    // snapshot; the program is not held up meanwhile.
    second.paused.store(true, Ordering::Relaxed);
    // PowerShell on Windows counts with a range (and slower, through the
    // console host); it also takes `$((…))`.
    let (count, last) = if info.os == "windows" {
        ("1..30000", "30000")
    } else {
        ("seq 1 200000", "200000")
    };
    second.type_text(channel, &format!("{count}; echo seq-$((1+1))done\r"));
    std::thread::sleep(Duration::from_secs(3));
    second.paused.store(false, Ordering::Relaxed);
    second.wait_for_line(channel, "seq-2done");
    second.wait_for_line(channel, last);

    assert_eq!(
        second.request(Request::Kill { key: key.clone() }),
        Ok(Response::Done)
    );
    assert!(
        second
            .request(Request::Attach {
                key: "missing".into()
            })
            .is_err()
    );
    assert_eq!(second.request(Request::Shutdown), Ok(Response::Done));
    second.close();
    let _ = std::fs::remove_dir_all(&state);
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

fn session_status(event: &protocol::Event, key: &str) -> Option<domain::session::Status> {
    match event {
        protocol::Event::Session { key: k, state, .. } if k == key => Some(state.shown_status()),
        _ => None,
    }
}

/// A workspace served by the agent: tree, a Claude Code session (the fake
/// one) with its hooks and status line, git and transcripts.
#[test]
fn workspace_sessions_report_their_state() {
    use domain::session::Status;
    if std::env::var("REPOHIVE_AGENT_SSH").is_ok() {
        return; // needs the local fake claude
    }
    let state = state_dir("workspace");
    let _ = std::fs::remove_dir_all(&state);
    let _cleanup = Cleanup(state.clone());
    let root = state.join("project");
    let claude_config = state.join("claude");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    std::fs::write(root.join("a.txt"), "one\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "first"]);
    std::fs::write(root.join("a.txt"), "one\ntwo\n").unwrap();

    let config = claude_config.to_str().unwrap();
    let mut connection = Connection::open(false, &state, &[("CLAUDE_CONFIG_DIR", config)]);
    let Ok(Response::Workspace(workspace)) = connection.request(Request::OpenWorkspace {
        path: root.to_string_lossy().into_owned(),
    }) else {
        panic!("not opened");
    };
    assert!(workspace.tree.is_empty() && workspace.sessions.is_empty());
    let tree = r#"{"tree":[]}"#.to_owned();
    let save = Request::SaveTree {
        workspace: workspace.id.clone(),
        tree: tree.clone(),
    };
    assert_eq!(connection.request(save), Ok(Response::Done));

    let key = "0b6c4a1e-9f3d-4e2a-8c7b-1d2e3f4a5b6c".to_owned();
    let claude_id = "5e1f7c2a-3b4d-4c6e-9f8a-7b6c5d4e3f2a".to_owned();
    let start = Request::StartSession(protocol::StartSession {
        workspace: workspace.id.clone(),
        key: key.clone(),
        claude_id: claude_id.clone(),
        command: fake_claude(),
        extra_args: Vec::new(),
        cols: 80,
        rows: 24,
    });
    assert_eq!(connection.request(start), Ok(Response::Done));
    connection.wait_event("started", |e| session_status(e, &key) == Some(Status::Idle));
    let channel = attach(&mut connection, &key);
    connection.wait_for_line(channel, ">");

    // A turn: working, then at rest; nobody marked it seen, so it finished
    // in the background.
    connection.type_text(channel, "hello agent\r");
    connection.wait_event("working", |e| {
        session_status(e, &key) == Some(Status::Working)
    });
    connection.wait_event("done", |e| {
        session_status(e, &key) == Some(Status::DoneInBackground)
    });
    connection.wait_event(
        "hook",
        |e| matches!(e, protocol::Event::Hook { event_name, .. } if event_name == "Stop"),
    );
    let seen = Request::Seen {
        workspace: workspace.id.clone(),
        key: key.clone(),
    };
    assert_eq!(connection.request(seen), Ok(Response::Done));
    connection.wait_event("seen", |e| session_status(e, &key) == Some(Status::Idle));
    connection.type_text(channel, "ask\r");
    connection.wait_event("waiting", |e| {
        session_status(e, &key) == Some(Status::NeedsInput)
    });
    connection.wait_event(
        "status line",
        |e| matches!(e, protocol::Event::Session { state, .. } if state.info.model == "Fake Model"),
    );

    // Git, next to the repositories.
    let query = protocol::OverviewQuery {
        workspace: workspace.id.clone(),
        depth: 3,
        skip_dirs: Vec::new(),
        show_ignored: false,
        ignored_excludes: Vec::new(),
        sessions: vec![(key.clone(), claude_id.clone())],
    };
    let Ok(Response::Json { value }) = connection.request(Request::Overview(query)) else {
        panic!("no overview");
    };
    let overview: infrastructure::overview::Overview = serde_json::from_value(value).unwrap();
    assert_eq!(overview.repos.len(), 1);
    let repo = &overview.repos[0];
    assert_eq!(repo.changes.len(), 1);
    let repo_path = repo.repo.path.to_string_lossy().into_owned();
    let Ok(Response::Json { value }) = connection.request(Request::Diff {
        repo: repo_path.clone(),
        change: repo.changes[0].change.clone(),
        has_head: true,
    }) else {
        panic!("no diff");
    };
    let diff: infrastructure::git::DiffResult = serde_json::from_value(value).unwrap();
    assert!(diff.lines.iter().any(|line| line.text.contains("two")));
    let Ok(Response::Json { value }) = connection.request(Request::Log {
        repo: repo_path,
        branch: None,
        has_upstream: false,
    }) else {
        panic!("no log");
    };
    let log: infrastructure::git::CommitLog = serde_json::from_value(value).unwrap();
    assert_eq!(log.commits.len(), 1);
    // Git only runs inside open workspaces.
    let outside = Request::Branches { repo: "/".into() };
    assert!(connection.request(outside).is_err());

    // The transcript the fake claude wrote.
    let transcripts = Request::Transcripts {
        workspace: workspace.id.clone(),
    };
    let Ok(Response::Transcripts { items }) = connection.request(transcripts) else {
        panic!("no transcripts");
    };
    assert!(items.iter().any(|item| item.id == claude_id), "{items:?}");
    let Ok(Response::Title { title }) = connection.request(Request::Title {
        workspace: workspace.id.clone(),
        claude_id: claude_id.clone(),
    }) else {
        panic!("no title");
    };
    assert_eq!(title, "Hello agent");

    // No plan until plan mode writes one; then the agent finds it through
    // the transcript.
    let plan = Request::Plan {
        workspace: workspace.id.clone(),
        claude_id: claude_id.clone(),
    };
    assert_eq!(
        connection.request(plan.clone()),
        Ok(Response::Plan {
            path: String::new(),
            text: String::new()
        })
    );
    connection.type_text(channel, "plan\r");
    connection.wait_event(
        "plan hook",
        |e| matches!(e, protocol::Event::Hook { event_name, .. } if event_name == "Stop"),
    );
    let Ok(Response::Plan { path, text }) = connection.request(plan) else {
        panic!("no plan");
    };
    assert!(path.ends_with(".md"), "{path}");
    assert!(text.starts_with("# Rate limiting for login"), "{text}");

    // Reopening shows the tree and the state kept by the agent.
    let Ok(Response::Workspace(again)) = connection.request(Request::OpenWorkspace {
        path: root.to_string_lossy().into_owned(),
    }) else {
        panic!("not reopened");
    };
    assert_eq!(again.tree, tree);
    assert_eq!(again.running, std::slice::from_ref(&key));

    connection.type_text(channel, "exit\r");
    connection.wait_event("exited", |e| {
        matches!(session_status(e, &key), Some(Status::Exited(_)))
    });
    assert_eq!(connection.request(Request::Shutdown), Ok(Response::Done));
    connection.close();
    let _ = std::fs::remove_dir_all(&state);
}

#[test]
fn files_are_uploaded_into_the_workspace() {
    const KEY: &str = "0b6c4a1e-9f3d-4e2a-8c7b-1d2e3f4a5b6c";
    use base64::Engine;
    use infrastructure::pastes;
    if std::env::var("REPOHIVE_AGENT_SSH").is_ok() {
        return; // reads the uploaded file from the local disk
    }
    let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    let state = state_dir("upload");
    let _ = std::fs::remove_dir_all(&state);
    let _cleanup = Cleanup(state.clone());
    let root = state.join("project");
    std::fs::create_dir_all(&root).unwrap();
    let mut connection = Connection::open(false, &state, &[]);
    let Ok(Response::Workspace(workspace)) = connection.request(Request::OpenWorkspace {
        path: root.to_string_lossy().into_owned(),
    }) else {
        panic!("not opened");
    };

    // A file of a few pieces arrives whole, under its name.
    let data: Vec<u8> = (0..2_500_000u32).map(|i| (i * 7 % 251) as u8).collect();
    let Ok(Response::Upload { id }) = connection.request(Request::UploadBegin {
        workspace: workspace.id.clone(),
        key: KEY.into(),
        name: "../../report v2.bin".into(),
        size: data.len() as u64,
    }) else {
        panic!("upload not started");
    };
    for chunk in data.chunks(pastes::CHUNK) {
        let sent = connection.request(Request::UploadChunk {
            id,
            data_base64: encode(chunk),
        });
        assert_eq!(sent, Ok(Response::Done));
    }
    let Ok(Response::Path { path }) = connection.request(Request::UploadEnd { id }) else {
        panic!("upload not finished");
    };
    assert!(
        path.starts_with(".repohive/pastes/") && path.ends_with("/report v2.bin"),
        "{path}"
    );
    assert_eq!(std::fs::read(root.join(&path)).unwrap(), data);
    let ignore = std::fs::read_to_string(root.join(".repohive/.gitignore")).unwrap();
    assert!(ignore.lines().any(|line| line == "*"));

    // The session's next prompt keeps a paste whose path it carries and
    // removes one it does not.
    let Ok(Response::Upload { id }) = connection.request(Request::UploadBegin {
        workspace: workspace.id.clone(),
        key: KEY.into(),
        name: "unsent.txt".into(),
        size: 2,
    }) else {
        panic!("upload not started");
    };
    let sent = connection.request(Request::UploadChunk {
        id,
        data_base64: encode(b"no"),
    });
    assert_eq!(sent, Ok(Response::Done));
    let Ok(Response::Path { path: unsent }) = connection.request(Request::UploadEnd { id }) else {
        panic!("upload not finished");
    };
    let prompt = serde_json::json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "5e1f7c2a-3b4d-4c6e-9f8a-7b6c5d4e3f2a",
        "prompt": format!("what is in \"{path}\"?"),
    });
    let hook = connection.request(Request::Hook {
        workspace: workspace.id.clone(),
        key: KEY.into(),
        payload: prompt.to_string(),
    });
    assert_eq!(hook, Ok(Response::Done));
    assert!(root.join(&path).exists(), "sent with the prompt");
    assert!(!root.join(&unsent).exists(), "left out of the prompt");

    // More than announced is refused, and nothing stays behind.
    let Ok(Response::Upload { id }) = connection.request(Request::UploadBegin {
        workspace: workspace.id.clone(),
        key: KEY.into(),
        name: "small.txt".into(),
        size: 4,
    }) else {
        panic!("upload not started");
    };
    let refused = connection.request(Request::UploadChunk {
        id,
        data_base64: encode(b"too long"),
    });
    assert!(refused.is_err(), "{refused:?}");
    assert!(connection.request(Request::UploadEnd { id }).is_err());
    let partial = std::fs::read_dir(root.join(".repohive/pastes/.partial")).unwrap();
    assert_eq!(partial.count(), 0);

    // Too large, or a workspace this connection did not open.
    let large = connection.request(Request::UploadBegin {
        workspace: workspace.id.clone(),
        key: KEY.into(),
        name: "big.iso".into(),
        size: pastes::MAX_FILE + 1,
    });
    assert!(large.is_err(), "{large:?}");
    let mut other = Connection::open(false, &state, &[]);
    let foreign = other.request(Request::UploadBegin {
        workspace: workspace.id.clone(),
        key: KEY.into(),
        name: "x.txt".into(),
        size: 1,
    });
    assert!(foreign.is_err(), "{foreign:?}");
    other.close();

    assert_eq!(connection.request(Request::Shutdown), Ok(Response::Done));
    connection.close();
}
