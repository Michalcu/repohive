//! The agent through its real entry point, `repohive-agent connect`.
//!
//! By default the agent runs locally with a private state folder. With
//! `REPOHIVE_AGENT_SSH` set (for example `ssh -F cfg host ./repohive-agent`)
//! the same test goes through SSH to an agent on another computer.
#![cfg(unix)]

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
    AgentMessage, ClientMessage, Frame, PROTOCOL_VERSION, Request, Response, StartTerminal,
    read_frame, read_handshake, write_frame,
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
}

fn state_dir() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("rh-agent-it-{}", std::process::id()))
}

impl Connection {
    fn open(banner: bool) -> Connection {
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
            Err(_) => {
                let agent = env!("CARGO_BIN_EXE_repohive-agent");
                let mut command = Command::new("sh");
                let echo = if banner {
                    "echo 'Welcome!'; echo 'MOTD'; "
                } else {
                    ""
                };
                command
                    .arg("-c")
                    .arg(format!("{echo}exec '{agent}' connect --nonce {nonce}"))
                    .env("XDG_STATE_HOME", state_dir());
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
            if let Some(AgentMessage::Response {
                id: answered,
                result,
            }) = self.apply(frame)
                && answered == id
            {
                return result;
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
                    self.apply(frame);
                    while let Ok(frame) = self.frames.try_recv() {
                        self.apply(frame);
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
    let _ = std::fs::remove_dir_all(state_dir());
    let key = format!("it-{}", std::process::id());

    let mut first = Connection::open(true);
    if std::env::var("REPOHIVE_AGENT_SSH").is_err() {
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
    let Ok(Response::Dir(home)) = first.request(Request::ListDir { path: "~".into() }) else {
        panic!("no listing");
    };
    assert_eq!(
        home.path,
        std::fs::canonicalize(&info.home)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or(info.home.clone())
    );

    let start = StartTerminal {
        key: key.clone(),
        command: "sh".into(),
        args: Vec::new(),
        env: vec![("PS1".into(), "$ ".into())],
        dir: info.home.clone(),
        cols: 60,
        rows: 12,
    };
    assert_eq!(
        first.request(Request::Start(start.clone())),
        Ok(Response::Done)
    );
    let channel = attach(&mut first, &key);
    first.type_text(channel, "echo hello-$((40+2))\r");
    first.wait_for_line(channel, "hello-42");

    // Output while nobody is connected must be there after reconnecting.
    first.type_text(channel, "sleep 1; echo away-$((6*7))\r");
    first.wait_for_line(channel, "away-$((6*7))");
    first.close();
    std::thread::sleep(Duration::from_secs(2));

    let mut second = Connection::open(false);
    let Ok(Response::Terminals { terminals }) = second.request(Request::ListTerminals) else {
        panic!("no terminals");
    };
    assert!(terminals.iter().any(|t| t.key == key && t.running));
    // Starting again leaves the running terminal alone.
    assert_eq!(second.request(Request::Start(start)), Ok(Response::Done));
    let channel = attach(&mut second, &key);
    second.wait_for_line(channel, "away-42");
    second.wait_for_line(channel, "hello-42");

    // A client that stops reading falls behind and catches up through a
    // snapshot; the program is not held up meanwhile.
    second.paused.store(true, Ordering::Relaxed);
    second.type_text(channel, "seq 1 200000; echo seq-$((1+1))done\r");
    std::thread::sleep(Duration::from_secs(3));
    second.paused.store(false, Ordering::Relaxed);
    second.wait_for_line(channel, "seq-2done");
    second.wait_for_line(channel, "200000");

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
    let _ = std::fs::remove_dir_all(state_dir());
}
