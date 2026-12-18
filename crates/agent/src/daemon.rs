//! The long-running agent: it owns the terminals, so they keep running while
//! no client is connected, and serves clients over a Unix socket that only
//! the same user can use.
//!
//! Every client has a bounded queue. Output that does not fit marks the
//! client as behind on that terminal; once its queue is empty it gets a
//! fresh snapshot of the screen instead of the output it missed. A slow
//! connection therefore never holds up a program, and a newly attached
//! client takes the same path: it starts "behind".

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{RecvTimeoutError, SyncSender, TryRecvError, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use infrastructure::pty::StartSpec;
use infrastructure::snapshot::{SNAPSHOT_HISTORY, ScreenSnapshot};
use infrastructure::terminal::{GridSize, Terminal, TerminalListener};
use protocol::{
    AgentMessage, ClientMessage, Event, Frame, PROTOCOL_VERSION, Request, Response, TerminalInfo,
    read_frame, write_frame,
};

use crate::paths::{AgentPaths, uid};
use crate::workspaces::{Shared, WorkspaceEntry};
use crate::{host, log};
use infrastructure::claude::TranscriptIndex;

/// Frames waiting for one client; programs write in small pieces, so the
/// bytes below are what really limits the queue.
const QUEUE_FRAMES: usize = 8192;
/// Terminal output waiting for one client before it counts as behind and
/// gets a snapshot instead.
const QUEUE_BYTES: usize = 2 * 1024 * 1024;
/// The agent ends after this long without terminals and clients.
const IDLE_EXIT: Duration = Duration::from_secs(30 * 60);

pub(crate) struct Entry {
    pub(crate) terminal: Arc<Terminal>,
    pub(crate) exit_code: Option<i32>,
}

struct Subscriber {
    client: u64,
    channel: u32,
    sender: SyncSender<Frame>,
    behind: Arc<AtomicBool>,
    /// Output bytes queued for the client and not yet written.
    queued: Arc<AtomicUsize>,
}

struct Attachment {
    key: String,
    terminal: Arc<Terminal>,
    behind: Arc<AtomicBool>,
}

type Attachments = Arc<Mutex<HashMap<u32, Attachment>>>;

pub struct Daemon {
    paths: AgentPaths,
    pub(crate) terminals: Mutex<HashMap<String, Entry>>,
    pub(crate) workspaces: Mutex<HashMap<String, WorkspaceEntry>>,
    shared: Arc<Shared>,
    /// Lock order: a terminal's screen, then this.
    subscribers: Mutex<HashMap<String, Vec<Subscriber>>>,
    clients: Mutex<HashMap<u64, SyncSender<Frame>>>,
    next_client: AtomicU64,
    last_activity: Mutex<Instant>,
    pub(crate) uploads: Mutex<crate::uploads::Uploads>,
    pub(crate) next_upload: AtomicU64,
}

pub fn run() -> anyhow::Result<()> {
    let paths = AgentPaths::resolve()?;
    paths.prepare()?;
    // Data of earlier versions was written with the user's umask.
    make_private(&paths.dir.join("workspaces"));
    crate::images::forget_old(&paths.dir);
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(&paths.lock)
        .context("could not open the lock file")?;
    // SAFETY: flock on a file descriptor that stays open; it fails with
    // EWOULDBLOCK when another agent holds the lock.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        log!("another agent is running");
        return Ok(());
    }
    // Who holds the lock, for people and tests that need to stop the agent.
    let _ = lock.set_len(0);
    let _ = (&lock).write_all(format!("{}\n", std::process::id()).as_bytes());
    // SAFETY: changing the disposition of SIGHUP has no preconditions; the
    // agent must not end when the session that started it goes away.
    unsafe {
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
    }
    let _ = fs::remove_file(&paths.socket);
    let listener = UnixListener::bind(&paths.socket)
        .with_context(|| format!("could not listen on {}", paths.socket.display()))?;
    fs::set_permissions(&paths.socket, fs::Permissions::from_mode(0o600))?;
    log!("agent {} listening", env!("CARGO_PKG_VERSION"));

    let shared = Arc::new(Shared {
        claude_config: crate::workspaces::claude_config_dir(),
        transcripts: Arc::new(TranscriptIndex::new()),
        data_root: paths.dir.join("workspaces"),
    });
    let daemon = Arc::new(Daemon {
        paths,
        terminals: Mutex::new(HashMap::new()),
        workspaces: Mutex::new(HashMap::new()),
        shared,
        subscribers: Mutex::new(HashMap::new()),
        clients: Mutex::new(HashMap::new()),
        next_client: AtomicU64::new(1),
        last_activity: Mutex::new(Instant::now()),
        uploads: Mutex::new(HashMap::new()),
        next_upload: AtomicU64::new(1),
    });
    {
        let daemon = daemon.clone();
        std::thread::Builder::new()
            .name("idle".into())
            .spawn(move || daemon.watch_idle())?;
    }
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        if peer_uid(&stream) != Some(uid()) {
            log!("refused a connection from another user");
            continue;
        }
        let daemon = daemon.clone();
        let _ = std::thread::Builder::new()
            .name("client".into())
            .spawn(move || daemon.serve(stream));
    }
    drop(lock);
    Ok(())
}

impl Daemon {
    pub(crate) fn shared(&self) -> Arc<Shared> {
        self.shared.clone()
    }

    /// Sends an event to some clients, waiting while their queues are full.
    pub(crate) fn send_event(&self, clients: &[u64], event: Event) {
        let frame = Frame::control(&AgentMessage::Event { event });
        let senders: Vec<SyncSender<Frame>> = {
            let all = self.clients.lock().expect("clients poisoned");
            clients.iter().filter_map(|c| all.get(c).cloned()).collect()
        };
        for sender in senders {
            let _ = sender.send(frame.clone());
        }
    }

    pub(crate) fn touch(&self) {
        *self.last_activity.lock().expect("activity poisoned") = Instant::now();
    }

    fn watch_idle(&self) {
        loop {
            std::thread::sleep(Duration::from_secs(60));
            self.forget_pastes();
            let running = self
                .terminals
                .lock()
                .expect("terminals poisoned")
                .values()
                .any(|entry| entry.exit_code.is_none());
            let clients = !self.clients.lock().expect("clients poisoned").is_empty();
            if running || clients {
                self.touch();
                continue;
            }
            let idle = self
                .last_activity
                .lock()
                .expect("activity poisoned")
                .elapsed();
            if idle >= IDLE_EXIT {
                log!("idle, ending");
                self.exit();
            }
        }
    }

    fn exit(&self) -> ! {
        for entry in self.terminals.lock().expect("terminals poisoned").values() {
            entry.terminal.kill();
        }
        let _ = fs::remove_file(&self.paths.socket);
        std::process::exit(0);
    }

    fn serve(self: Arc<Self>, stream: UnixStream) {
        self.touch();
        let client = self.next_client.fetch_add(1, Ordering::Relaxed);
        if let Err(error) = self.clone().serve_client(client, stream) {
            log!("client {client}: {error:#}");
        }
        self.clients
            .lock()
            .expect("clients poisoned")
            .remove(&client);
        self.client_gone(client);
        self.uploads_gone(client);
        for list in self
            .subscribers
            .lock()
            .expect("subscribers poisoned")
            .values_mut()
        {
            list.retain(|subscriber| subscriber.client != client);
        }
        self.touch();
    }

    fn serve_client(self: Arc<Self>, client: u64, stream: UnixStream) -> anyhow::Result<()> {
        let mut writer = stream.try_clone()?;
        writer.write_all(
            format!(
                "{} {} {}\n",
                env!("CARGO_PKG_VERSION"),
                PROTOCOL_VERSION,
                PROTOCOL_VERSION
            )
            .as_bytes(),
        )?;
        let (sender, receiver) = sync_channel::<Frame>(QUEUE_FRAMES);
        let queued = Arc::new(AtomicUsize::new(0));
        self.clients
            .lock()
            .expect("clients poisoned")
            .insert(client, sender.clone());
        let attachments: Attachments = Arc::new(Mutex::new(HashMap::new()));
        {
            let attachments = attachments.clone();
            let queued = queued.clone();
            std::thread::Builder::new()
                .name("client-writer".into())
                .spawn(move || {
                    let _ = write_loop(writer, receiver, attachments, queued);
                })?;
        }

        let mut reader = BufReader::new(stream);
        let mut next_channel = 1u32;
        while let Some(frame) = read_frame(&mut reader)? {
            match frame {
                Frame::Control(data) => {
                    let (id, request) = match Frame::parse_control::<ClientMessage>(&data) {
                        Ok(ClientMessage::Request { id, request }) => (id, request),
                        // A newer client may ask for something this agent
                        // does not know; that request fails, the
                        // connection stays.
                        Err(_) => {
                            let id = serde_json::from_slice::<serde_json::Value>(&data)
                                .ok()
                                .and_then(|value| value.get("id")?.as_u64())
                                .context("a message without an ID")?;
                            let answer = AgentMessage::Response {
                                id,
                                result: Err(format!(
                                    "the agent {} on the server does not know this request; \
                                     restart it (Settings › Server) to update it",
                                    env!("CARGO_PKG_VERSION")
                                )),
                            };
                            if sender.send(Frame::control(&answer)).is_err() {
                                break;
                            }
                            continue;
                        }
                    };
                    if Daemon::is_slow(&request) {
                        let daemon = self.clone();
                        let sender = sender.clone();
                        std::thread::Builder::new()
                            .name("request".into())
                            .spawn(move || {
                                let result = daemon
                                    .answer_slow(request)
                                    .map_err(|error| format!("{error:#}"));
                                let answer = AgentMessage::Response { id, result };
                                let _ = sender.send(Frame::control(&answer));
                            })?;
                        continue;
                    }
                    let shutdown = request == Request::Shutdown;
                    let mut pending = None;
                    let result = self
                        .handle(
                            client,
                            request,
                            (&sender, &queued),
                            &attachments,
                            &mut next_channel,
                            &mut pending,
                        )
                        .map_err(|error| format!("{error:#}"));
                    let answer = AgentMessage::Response { id, result };
                    if sender.send(Frame::control(&answer)).is_err() {
                        break;
                    }
                    // Registered after the answer is queued, so that the
                    // snapshot follows the answer that names its channel.
                    if let Some((channel, attachment)) = pending {
                        attachments
                            .lock()
                            .expect("attachments poisoned")
                            .insert(channel, attachment);
                    }
                    if shutdown {
                        std::thread::sleep(Duration::from_millis(200));
                        self.exit();
                    }
                }
                Frame::Input { channel, data } => {
                    let terminal = attachments
                        .lock()
                        .expect("attachments poisoned")
                        .get(&channel)
                        .map(|attachment| attachment.terminal.clone());
                    if let Some(terminal) = terminal {
                        let _ = terminal.write(&data);
                    }
                }
                Frame::Output { .. } | Frame::Snapshot { .. } => bail!("unexpected frame"),
            }
        }
        Ok(())
    }

    fn handle(
        self: &Arc<Self>,
        client: u64,
        request: Request,
        (sender, queued): (&SyncSender<Frame>, &Arc<AtomicUsize>),
        attachments: &Attachments,
        next_channel: &mut u32,
        pending: &mut Option<(u32, Attachment)>,
    ) -> anyhow::Result<Response> {
        Ok(match request {
            Request::Hello => Response::Hello(host::info()),
            Request::SaveImage { png_base64 } => {
                let path = crate::images::save(&self.paths.dir, &png_base64)?;
                Response::Path { path }
            }
            Request::UploadBegin {
                workspace,
                key,
                name,
                size,
            } => self.upload_begin(client, &workspace, &key, &name, size)?,
            Request::UploadChunk { id, data_base64 } => {
                self.upload_chunk(client, id, &data_base64)?
            }
            Request::UploadEnd { id } => self.upload_end(client, id)?,
            Request::OpenWorkspace { path } => self.open_workspace(client, &path)?,
            Request::SaveTree { workspace, tree } => self.save_tree(client, &workspace, tree)?,
            Request::StartSession(start) => self.start_session(start)?,
            Request::Seen { workspace, key } => self.seen(&workspace, &key)?,
            Request::RemoveSession { workspace, key } => self.remove_session(&workspace, &key)?,
            Request::Hook {
                workspace,
                key,
                payload,
            } => self.hook(&workspace, &key, &payload)?,
            Request::StatusLine {
                workspace,
                key,
                payload,
            } => self.status_line(&workspace, &key, &payload)?,
            Request::ListDir { .. }
            | Request::Overview(_)
            | Request::Diff { .. }
            | Request::Log { .. }
            | Request::Branches { .. }
            | Request::Transcripts { .. }
            | Request::Title { .. }
            | Request::Plan { .. } => self.answer_slow(request)?,
            Request::StartShell {
                workspace,
                shell,
                cols,
                rows,
            } => self.start_shell(&workspace, shell, cols, rows)?,
            Request::Attach { key } => {
                let terminal = self
                    .terminals
                    .lock()
                    .expect("terminals poisoned")
                    .get(&key)
                    .map(|entry| entry.terminal.clone())
                    .with_context(|| format!("no terminal {key}"))?;
                let channel = *next_channel;
                *next_channel += 1;
                // Behind from the start: output is held back until the
                // writer has sent a snapshot, after the answer below.
                let behind = Arc::new(AtomicBool::new(true));
                self.subscribers
                    .lock()
                    .expect("subscribers poisoned")
                    .entry(key.clone())
                    .or_default()
                    .push(Subscriber {
                        client,
                        channel,
                        sender: sender.clone(),
                        behind: behind.clone(),
                        queued: queued.clone(),
                    });
                *pending = Some((
                    channel,
                    Attachment {
                        key,
                        terminal,
                        behind,
                    },
                ));
                Response::Attached { channel }
            }
            Request::Detach { channel } => {
                let removed = attachments
                    .lock()
                    .expect("attachments poisoned")
                    .remove(&channel);
                if let Some(attachment) = removed
                    && let Some(list) = self
                        .subscribers
                        .lock()
                        .expect("subscribers poisoned")
                        .get_mut(&attachment.key)
                {
                    list.retain(|s| !(s.client == client && s.channel == channel));
                }
                Response::Done
            }
            Request::Resize {
                channel,
                cols,
                rows,
            } => {
                let (key, terminal) = attachments
                    .lock()
                    .expect("attachments poisoned")
                    .get(&channel)
                    .map(|attachment| (attachment.key.clone(), attachment.terminal.clone()))
                    .context("not attached")?;
                let changed = terminal.size() != GridSize { cols, rows };
                terminal.resize(GridSize { cols, rows });
                // Every mirror of the terminal takes the new size from a
                // fresh snapshot; output for the old size is not enough.
                if changed
                    && let Some(list) = self
                        .subscribers
                        .lock()
                        .expect("subscribers poisoned")
                        .get(&key)
                {
                    for subscriber in list {
                        subscriber.behind.store(true, Ordering::Release);
                    }
                }
                Response::Done
            }
            Request::Kill { key } => {
                if let Some(entry) = self.terminals.lock().expect("terminals poisoned").get(&key) {
                    entry.terminal.kill();
                }
                Response::Done
            }
            Request::ListTerminals => {
                let terminals = self.terminals.lock().expect("terminals poisoned");
                let mut list: Vec<TerminalInfo> = terminals
                    .iter()
                    .map(|(key, entry)| TerminalInfo {
                        key: key.clone(),
                        running: entry.exit_code.is_none(),
                        exit_code: entry.exit_code,
                    })
                    .collect();
                list.sort_by(|a, b| a.key.cmp(&b.key));
                Response::Terminals { terminals: list }
            }
            Request::Shutdown => Response::Done,
        })
    }

    /// Starts a terminal unless one with the key runs already.
    pub(crate) fn start(self: &Arc<Self>, key: &str, spec: StartSpec) -> anyhow::Result<()> {
        let mut terminals = self.terminals.lock().expect("terminals poisoned");
        if let Some(entry) = terminals.get(key)
            && entry.exit_code.is_none()
        {
            return Ok(());
        }
        let listener: Arc<dyn TerminalListener> = self.clone();
        let terminal = Terminal::spawn(key, &spec, listener)?;
        terminals.insert(
            key.to_owned(),
            Entry {
                terminal: Arc::new(terminal),
                exit_code: None,
            },
        );
        Ok(())
    }
}

impl TerminalListener for Daemon {
    fn output(&self, _key: &str) {}

    fn data(&self, key: &str, data: &[u8]) {
        let mut subscribers = self.subscribers.lock().expect("subscribers poisoned");
        let Some(list) = subscribers.get_mut(key) else {
            return;
        };
        list.retain(|subscriber| {
            if subscriber.behind.load(Ordering::Acquire) {
                return true;
            }
            if subscriber.queued.load(Ordering::Acquire) + data.len() > QUEUE_BYTES {
                subscriber.behind.store(true, Ordering::Release);
                return true;
            }
            let frame = Frame::Output {
                channel: subscriber.channel,
                data: data.to_vec(),
            };
            match subscriber.sender.try_send(frame) {
                Ok(()) => {
                    subscriber.queued.fetch_add(data.len(), Ordering::AcqRel);
                    true
                }
                Err(TrySendError::Full(_)) => {
                    subscriber.behind.store(true, Ordering::Release);
                    true
                }
                Err(TrySendError::Disconnected(_)) => false,
            }
        });
    }

    fn exited(&self, key: &str, exit_code: i32) {
        if let Some(entry) = self
            .terminals
            .lock()
            .expect("terminals poisoned")
            .get_mut(key)
        {
            entry.exit_code = Some(exit_code);
        }
        self.session_exited(key, exit_code);
        let event = Frame::control(&AgentMessage::Event {
            event: Event::Exited {
                key: key.to_owned(),
                code: exit_code,
            },
        });
        let clients: Vec<SyncSender<Frame>> = self
            .clients
            .lock()
            .expect("clients poisoned")
            .values()
            .cloned()
            .collect();
        for client in clients {
            let _ = client.send(event.clone());
        }
        self.touch();
    }
}

/// Writes queued frames; when the queue runs empty, sends snapshots to
/// terminals the client fell behind on.
fn write_loop(
    stream: UnixStream,
    receiver: std::sync::mpsc::Receiver<Frame>,
    attachments: Attachments,
    queued: Arc<AtomicUsize>,
) -> io::Result<()> {
    let mut out = BufWriter::new(stream);
    let mut last_snapshots: HashMap<u32, Instant> = HashMap::new();
    loop {
        let frame = match receiver.try_recv() {
            Ok(frame) => frame,
            Err(TryRecvError::Disconnected) => return Ok(()),
            Err(TryRecvError::Empty) => {
                catch_up(&mut out, &attachments, &mut last_snapshots)?;
                out.flush()?;
                match receiver.recv_timeout(Duration::from_millis(100)) {
                    Ok(frame) => frame,
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => return Ok(()),
                }
            }
        };
        write_frame(&mut out, &frame)?;
        if let Frame::Output { data, .. } = &frame {
            queued.fetch_sub(data.len(), Ordering::AcqRel);
        }
    }
}

/// While a program floods its terminal, a client that fell behind gets a
/// snapshot at most this often; otherwise once the output pauses.
const CATCH_UP_INTERVAL: Duration = Duration::from_secs(1);
const OUTPUT_PAUSE: Duration = Duration::from_millis(100);

fn catch_up(
    out: &mut impl Write,
    attachments: &Attachments,
    last_snapshots: &mut HashMap<u32, Instant>,
) -> io::Result<()> {
    let behind: Vec<(u32, Arc<Terminal>, Arc<AtomicBool>)> = attachments
        .lock()
        .expect("attachments poisoned")
        .iter()
        .filter(|(_, attachment)| attachment.behind.load(Ordering::Acquire))
        .map(|(channel, a)| (*channel, a.terminal.clone(), a.behind.clone()))
        .collect();
    for (channel, terminal, flag) in behind {
        let recent = last_snapshots
            .get(&channel)
            .is_some_and(|at| at.elapsed() < CATCH_UP_INTERVAL);
        if recent && terminal.last_output().elapsed() < OUTPUT_PAUSE {
            continue;
        }
        last_snapshots.insert(channel, Instant::now());
        let data = {
            let screen = terminal.screen().lock().expect("screen poisoned");
            let data = ScreenSnapshot::of(&screen, SNAPSHOT_HISTORY).to_bytes();
            // Output after this point is queued behind the snapshot.
            flag.store(false, Ordering::Release);
            data
        };
        write_frame(out, &Frame::Snapshot { channel, data })?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    let mut credentials = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: 0,
    };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the buffer and its length describe a valid ucred structure.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credentials as *mut libc::ucred).cast(),
            &mut length,
        )
    };
    (result == 0).then_some(credentials.uid)
}

#[cfg(not(target_os = "linux"))]
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    let mut uid = u32::MAX;
    let mut gid = 0;
    // SAFETY: both pointers are valid for writing.
    let result = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
    (result == 0).then_some(uid)
}

/// Makes a folder of agent data and everything in it private.
fn make_private(dir: &std::path::Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => make_private(&path),
            Ok(kind) if kind.is_file() => {
                let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
            }
            _ => {}
        }
    }
}

/// Reads the line the daemon sends first: version, lowest and highest
/// protocol.
pub fn read_greeting<R: BufRead>(reader: &mut R) -> anyhow::Result<(String, u32, u32)> {
    let mut line = String::new();
    Read::take(&mut *reader, 256).read_line(&mut line)?;
    let words: Vec<&str> = line.split_ascii_whitespace().collect();
    match words.as_slice() {
        [version, min, max] => Ok((version.to_string(), min.parse()?, max.parse()?)),
        _ => bail!("unexpected greeting from the agent"),
    }
}
