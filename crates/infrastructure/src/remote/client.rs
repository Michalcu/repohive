//! The client side of a connection to `repohive-agent`.
//!
//! One reader thread takes frames apart: answers go to the callback of their
//! request (called on the reader thread, before the next frame is read, so
//! that an attach registers its terminal before the snapshot arrives),
//! snapshots and output to the mirrored terminal of their channel, events to
//! the connection's event handler.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use anyhow::{Context, bail};
use protocol::{
    AgentMessage, ClientMessage, Event, Frame, Handshake, PROTOCOL_VERSION, Request, Response,
    read_frame, read_handshake, write_frame,
};

use crate::snapshot::ScreenSnapshot;
use crate::terminal::{GridSize, RemoteLink, Terminal, TerminalListener};

type Callback = Box<dyn FnOnce(Result<Response, String>) + Send>;

/// What happens on a connection besides answers.
#[derive(Debug, Clone, PartialEq)]
pub enum ConnectionEvent {
    Agent(Event),
    /// The connection ended; `None` when it was closed on purpose.
    Closed(Option<String>),
}

pub type EventHandler = Box<dyn Fn(ConnectionEvent) + Send + Sync>;

pub struct RemoteClient {
    writer: Mutex<Box<dyn Write + Send>>,
    pending: Mutex<HashMap<u64, Callback>>,
    mirrors: Mutex<HashMap<u32, Arc<Terminal>>>,
    next_id: AtomicU64,
    child: Mutex<Option<Child>>,
    closing: AtomicBool,
    events: EventHandler,
    pub handshake: Handshake,
    /// What the server printed before the handshake (login banners).
    pub preamble: String,
}

impl RemoteClient {
    /// Starts `command` (usually `ssh … repohive-agent connect --nonce N`)
    /// and waits for the agent's handshake.
    pub fn spawn(
        mut command: Command,
        nonce: &str,
        events: EventHandler,
    ) -> anyhow::Result<Arc<Self>> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("could not start ssh")?;
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let stderr = child.stderr.take().expect("piped");
        let errors = Arc::new(Mutex::new(String::new()));
        {
            let errors = errors.clone();
            std::thread::Builder::new()
                .name("ssh-stderr".into())
                .spawn(move || {
                    for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                        let mut errors = errors.lock().expect("errors poisoned");
                        if errors.len() < 16 * 1024 {
                            errors.push_str(&line);
                            errors.push('\n');
                        }
                    }
                })?;
        }
        let mut reader = BufReader::new(stdout);
        let (handshake, preamble) = match read_handshake(&mut reader, nonce) {
            Ok(found) => found,
            Err(error) => {
                let _ = child.wait();
                std::thread::sleep(Duration::from_millis(100));
                let detail = errors.lock().expect("errors poisoned").trim().to_owned();
                if detail.is_empty() {
                    return Err(error).context("the agent did not answer");
                }
                bail!("{detail}");
            }
        };
        if !handshake.supports(PROTOCOL_VERSION) {
            let _ = child.kill();
            bail!(
                "the agent {} on the server speaks protocol {}–{}, this app {PROTOCOL_VERSION}",
                handshake.agent_version,
                handshake.min_protocol,
                handshake.max_protocol
            );
        }
        let client = Arc::new(Self {
            writer: Mutex::new(Box::new(stdin)),
            pending: Mutex::new(HashMap::new()),
            mirrors: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            child: Mutex::new(Some(child)),
            closing: AtomicBool::new(false),
            events,
            handshake,
            preamble,
        });
        let weak = Arc::downgrade(&client);
        std::thread::Builder::new()
            .name("agent-reader".into())
            .spawn(move || read_loop(weak, reader, errors))?;
        Ok(client)
    }

    fn send(&self, frame: &Frame) -> std::io::Result<()> {
        let mut writer = self.writer.lock().expect("writer poisoned");
        write_frame(&mut *writer, frame)?;
        writer.flush()
    }

    /// Sends a request; `callback` runs on the reader thread with the answer,
    /// or with an error when the connection ends first.
    pub fn request(
        &self,
        request: Request,
        callback: impl FnOnce(Result<Response, String>) + Send + 'static,
    ) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.pending
            .lock()
            .expect("pending poisoned")
            .insert(id, Box::new(callback));
        let message = ClientMessage::Request { id, request };
        if let Err(error) = self.send(&Frame::control(&message))
            && let Some(callback) = self.pending.lock().expect("pending poisoned").remove(&id)
        {
            callback(Err(format!("the connection is closed: {error}")));
        }
    }

    /// Sends a request and waits for its answer. Not for the UI thread.
    pub fn call(&self, request: Request, timeout: Duration) -> Result<Response, String> {
        let (sender, receiver) = channel();
        self.request(request, move |result| {
            let _ = sender.send(result);
        });
        receiver
            .recv_timeout(timeout)
            .unwrap_or_else(|_| Err("the agent did not answer in time".to_owned()))
    }

    /// Mirrors a terminal of the agent. The returned terminal shows the
    /// screen once the snapshot arrives; input and resizing go to the agent.
    pub fn attach(
        self: &Arc<Self>,
        key: &str,
        size: GridSize,
        listener: Arc<dyn TerminalListener>,
        timeout: Duration,
    ) -> Result<Arc<Terminal>, String> {
        let (sender, receiver) = channel();
        let weak = Arc::downgrade(self);
        let key_owned = key.to_owned();
        self.request(
            Request::Attach {
                key: key.to_owned(),
            },
            move |result| {
                let result = match (result, weak.upgrade()) {
                    (Ok(Response::Attached { channel }), Some(client)) => {
                        let link = Arc::new(Link {
                            client: Arc::downgrade(&client),
                            channel,
                            key: key_owned.clone(),
                        });
                        let terminal = Arc::new(Terminal::mirror(&key_owned, size, link, listener));
                        client
                            .mirrors
                            .lock()
                            .expect("mirrors poisoned")
                            .insert(channel, terminal.clone());
                        // The agent's terminal takes the size of the client
                        // that shows it.
                        let resize = Request::Resize {
                            channel,
                            cols: size.cols,
                            rows: size.rows,
                        };
                        client.request(resize, |_| {});
                        Ok(terminal)
                    }
                    (Ok(other), _) => Err(format!("unexpected answer {other:?}")),
                    (Err(error), _) => Err(error),
                };
                let _ = sender.send(result);
            },
        );
        receiver
            .recv_timeout(timeout)
            .unwrap_or_else(|_| Err("the agent did not answer in time".to_owned()))
    }

    /// Stops mirroring; the terminal keeps running on the agent.
    pub fn detach(&self, terminal: &Terminal) {
        let channel = {
            let mut mirrors = self.mirrors.lock().expect("mirrors poisoned");
            let channel = mirrors
                .iter()
                .find(|(_, mirror)| std::ptr::eq(mirror.as_ref(), terminal))
                .map(|(channel, _)| *channel);
            if let Some(channel) = channel {
                mirrors.remove(&channel);
            }
            channel
        };
        if let Some(channel) = channel {
            self.request(Request::Detach { channel }, |_| {});
        }
    }

    pub fn is_open(&self) -> bool {
        self.child
            .lock()
            .expect("child poisoned")
            .as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(None)))
    }

    /// Ends the connection; the agent and its terminals keep running.
    pub fn close(&self) {
        self.closing.store(true, Ordering::Relaxed);
        if let Some(mut child) = self.child.lock().expect("child poisoned").take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for RemoteClient {
    fn drop(&mut self) {
        self.close();
    }
}

fn read_loop(client: Weak<RemoteClient>, mut reader: impl Read, errors: Arc<Mutex<String>>) {
    let reason = loop {
        let frame = match read_frame(&mut reader) {
            Ok(Some(frame)) => frame,
            Ok(None) => break None,
            Err(error) => break Some(error.to_string()),
        };
        let Some(client) = client.upgrade() else {
            return;
        };
        match frame {
            Frame::Control(data) => match Frame::parse_control::<AgentMessage>(&data) {
                Ok(AgentMessage::Response { id, result }) => {
                    let callback = client.pending.lock().expect("pending poisoned").remove(&id);
                    if let Some(callback) = callback {
                        callback(result);
                    }
                }
                Ok(AgentMessage::Event { event }) => (client.events)(ConnectionEvent::Agent(event)),
                Err(error) => break Some(error.to_string()),
            },
            Frame::Snapshot { channel, data } => {
                let mirror = client
                    .mirrors
                    .lock()
                    .expect("mirrors poisoned")
                    .get(&channel)
                    .cloned();
                if let Some(mirror) = mirror {
                    match ScreenSnapshot::from_bytes(&data) {
                        Ok(snapshot) => mirror.restore(snapshot),
                        Err(error) => break Some(format!("bad snapshot: {error}")),
                    }
                }
            }
            Frame::Output { channel, data } => {
                let mirror = client
                    .mirrors
                    .lock()
                    .expect("mirrors poisoned")
                    .get(&channel)
                    .cloned();
                if let Some(mirror) = mirror {
                    mirror.feed(&data);
                }
            }
            Frame::Input { .. } => break Some("the agent sent input".to_owned()),
        }
    };
    let Some(client) = client.upgrade() else {
        return;
    };
    let pending: Vec<Callback> = client
        .pending
        .lock()
        .expect("pending poisoned")
        .drain()
        .map(|(_, callback)| callback)
        .collect();
    for callback in pending {
        callback(Err("the connection ended".to_owned()));
    }
    let reason = if client.closing.load(Ordering::Relaxed) {
        None
    } else {
        std::thread::sleep(Duration::from_millis(100));
        let detail = errors.lock().expect("errors poisoned").trim().to_owned();
        Some(match (reason, detail.is_empty()) {
            (Some(reason), true) => reason,
            (_, false) => detail,
            (None, true) => "the connection ended".to_owned(),
        })
    };
    (client.events)(ConnectionEvent::Closed(reason));
}

struct Link {
    client: Weak<RemoteClient>,
    channel: u32,
    key: String,
}

impl RemoteLink for Link {
    fn write(&self, data: &[u8]) -> std::io::Result<()> {
        let client = self
            .client
            .upgrade()
            .ok_or_else(|| std::io::Error::other("disconnected"))?;
        client.send(&Frame::Input {
            channel: self.channel,
            data: data.to_vec(),
        })
    }

    fn resize(&self, size: GridSize) {
        if let Some(client) = self.client.upgrade() {
            let request = Request::Resize {
                channel: self.channel,
                cols: size.cols,
                rows: size.rows,
            };
            client.request(request, |_| {});
        }
    }

    fn kill(&self) {
        if let Some(client) = self.client.upgrade() {
            client.request(
                Request::Kill {
                    key: self.key.clone(),
                },
                |_| {},
            );
        }
    }
}
