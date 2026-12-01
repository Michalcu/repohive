//! A pseudo-terminal with a running process and the emulated screen.

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi::Processor;
use anyhow::Context;
use portable_pty::{ChildKiller, MasterPty, PtySize, native_pty_system};

use crate::pty::{StartSpec, command_builder};

pub use alacritty_terminal;

/// Lines of history kept above the screen.
pub const SCROLLBACK_LINES: usize = 10_000;

/// Receives what happens in a terminal; called from background threads.
pub trait TerminalListener: Send + Sync + 'static {
    /// New output was applied to the screen.
    fn output(&self, key: &str);
    /// The output itself, called while the screen is still locked: whoever
    /// takes a snapshot under the same lock gets exactly the output that
    /// follows it.
    fn data(&self, _key: &str, _data: &[u8]) {}
    /// The process ended.
    fn exited(&self, key: &str, exit_code: i32);
    /// The program asked to put text into the clipboard (OSC 52).
    fn clipboard_store(&self, _key: &str, _text: String) {}
}

/// The size of the terminal in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridSize {
    pub cols: u16,
    pub rows: u16,
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows as usize
    }

    fn screen_lines(&self) -> usize {
        self.rows as usize
    }

    fn columns(&self) -> usize {
        self.cols as usize
    }
}

type SharedWriter = Arc<Mutex<Box<dyn Write + Send>>>;

/// Passes requests of the emulator on: answers to queries go back to the
/// program, clipboard requests to the listener. A mirror of a terminal on
/// another computer has no writer: the emulator there answers the program.
#[derive(Clone)]
pub struct Proxy {
    key: Arc<str>,
    writer: Option<SharedWriter>,
    listener: Arc<dyn TerminalListener>,
}

impl EventListener for Proxy {
    fn send_event(&self, event: Event) {
        match event {
            Event::PtyWrite(text) => {
                if let Some(writer) = &self.writer
                    && let Ok(mut writer) = writer.lock()
                {
                    let _ = writer.write_all(text.as_bytes());
                    let _ = writer.flush();
                }
            }
            Event::ClipboardStore(_, text) => self.listener.clipboard_store(&self.key, text),
            _ => {}
        }
    }
}

pub type Screen = Term<Proxy>;

/// Where the input of a mirrored terminal goes: the agent that runs it.
pub trait RemoteLink: Send + Sync + 'static {
    fn write(&self, data: &[u8]) -> std::io::Result<()>;
    fn resize(&self, size: GridSize);
    fn kill(&self);
}

enum Backing {
    Pty {
        writer: SharedWriter,
        master: Mutex<Box<dyn MasterPty + Send>>,
        killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    },
    /// The process runs on another computer; output arrives through `feed`.
    Mirror {
        link: Arc<dyn RemoteLink>,
        parser: Box<Mutex<Processor>>,
        key: Arc<str>,
        listener: Arc<dyn TerminalListener>,
    },
}

/// A running terminal: a process on a pseudo-terminal here, or the mirror of
/// one on another computer. Dropping it does not end the process; call `kill`.
pub struct Terminal {
    screen: Arc<Mutex<Screen>>,
    backing: Backing,
    last_output: Arc<Mutex<Instant>>,
    size: Mutex<GridSize>,
}

impl Terminal {
    pub fn spawn(
        key: &str,
        spec: &StartSpec,
        listener: Arc<dyn TerminalListener>,
    ) -> anyhow::Result<Self> {
        let size = GridSize {
            cols: spec.cols.max(2),
            rows: spec.rows.max(1),
        };
        let pair = native_pty_system()
            .openpty(pty_size(size))
            .context("could not open a pseudo-terminal")?;
        let mut child = pair
            .slave
            .spawn_command(command_builder(spec))
            .with_context(|| format!("could not start `{}`", spec.command))?;
        drop(pair.slave);

        let reader = pair.master.try_clone_reader()?;
        let writer: SharedWriter = Arc::new(Mutex::new(pair.master.take_writer()?));
        let key: Arc<str> = Arc::from(key);
        let proxy = Proxy {
            key: key.clone(),
            writer: Some(writer.clone()),
            listener: listener.clone(),
        };
        let config = Config {
            scrolling_history: SCROLLBACK_LINES,
            ..Config::default()
        };
        let screen = Arc::new(Mutex::new(Term::new(config, &size, proxy)));
        let last_output = Arc::new(Mutex::new(Instant::now()));
        let killer = child.clone_killer();

        spawn_reader(
            key.clone(),
            reader,
            screen.clone(),
            last_output.clone(),
            listener.clone(),
        );
        let exit_key = key.clone();
        std::thread::Builder::new()
            .name(format!("pty-wait-{exit_key}"))
            .spawn(move || {
                let code = match child.wait() {
                    Ok(status) => status.exit_code() as i32,
                    Err(_) => -1,
                };
                listener.exited(&exit_key, code);
            })?;

        Ok(Self {
            screen,
            backing: Backing::Pty {
                writer,
                master: Mutex::new(pair.master),
                killer: Mutex::new(killer),
            },
            last_output,
            size: Mutex::new(size),
        })
    }

    /// The mirror of a terminal that runs on another computer. It shows
    /// nothing until the first snapshot arrives through `restore`.
    pub fn mirror(
        key: &str,
        size: GridSize,
        link: Arc<dyn RemoteLink>,
        listener: Arc<dyn TerminalListener>,
    ) -> Self {
        let key: Arc<str> = Arc::from(key);
        let proxy = Proxy {
            key: key.clone(),
            writer: None,
            listener: listener.clone(),
        };
        let config = Config {
            scrolling_history: SCROLLBACK_LINES,
            ..Config::default()
        };
        Self {
            screen: Arc::new(Mutex::new(Term::new(config, &size, proxy))),
            backing: Backing::Mirror {
                link,
                parser: Box::new(Mutex::new(Processor::new())),
                key,
                listener,
            },
            last_output: Arc::new(Mutex::new(Instant::now())),
            size: Mutex::new(size),
        }
    }

    /// Output of the remote process, in order, after the last snapshot.
    pub fn feed(&self, data: &[u8]) {
        let Backing::Mirror {
            parser,
            key,
            listener,
            ..
        } = &self.backing
        else {
            return;
        };
        {
            let mut screen = self.screen.lock().expect("screen poisoned");
            parser
                .lock()
                .expect("parser poisoned")
                .advance(&mut *screen, data);
        }
        *self.last_output.lock().expect("last output poisoned") = Instant::now();
        listener.output(key);
    }

    /// Replaces the screen with a snapshot from the agent.
    pub fn restore(&self, snapshot: crate::snapshot::ScreenSnapshot) {
        let Backing::Mirror {
            parser,
            key,
            listener,
            ..
        } = &self.backing
        else {
            return;
        };
        {
            let mut screen = self.screen.lock().expect("screen poisoned");
            *parser.lock().expect("parser poisoned") = Processor::new();
            snapshot.apply(&mut screen);
        }
        listener.output(key);
    }

    pub fn is_mirror(&self) -> bool {
        matches!(self.backing, Backing::Mirror { .. })
    }

    /// The emulated screen; lock it only briefly.
    pub fn screen(&self) -> &Arc<Mutex<Screen>> {
        &self.screen
    }

    pub fn write(&self, data: &[u8]) -> std::io::Result<()> {
        match &self.backing {
            Backing::Pty { writer, .. } => {
                let mut writer = writer.lock().expect("pty writer poisoned");
                writer.write_all(data)?;
                writer.flush()
            }
            Backing::Mirror { link, .. } => link.write(data),
        }
    }

    pub fn resize(&self, size: GridSize) {
        let size = GridSize {
            cols: size.cols.max(2),
            rows: size.rows.max(1),
        };
        {
            let mut current = self.size.lock().expect("size poisoned");
            if *current == size {
                return;
            }
            *current = size;
        }
        match &self.backing {
            Backing::Pty { master, .. } => {
                self.screen.lock().expect("screen poisoned").resize(size);
                let _ = master
                    .lock()
                    .expect("master poisoned")
                    .resize(pty_size(size));
            }
            // The agent resizes its screen and the next snapshot or output
            // brings the result; resizing the mirror here would let the two
            // drift apart.
            Backing::Mirror { link, .. } => link.resize(size),
        }
    }

    pub fn size(&self) -> GridSize {
        *self.size.lock().expect("size poisoned")
    }

    /// When the program last printed something.
    pub fn last_output(&self) -> Instant {
        *self.last_output.lock().expect("last output poisoned")
    }

    pub fn kill(&self) {
        match &self.backing {
            Backing::Pty { killer, .. } => {
                let _ = killer.lock().expect("killer poisoned").kill();
            }
            Backing::Mirror { link, .. } => link.kill(),
        }
    }
}

fn pty_size(size: GridSize) -> PtySize {
    PtySize {
        rows: size.rows,
        cols: size.cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

fn spawn_reader(
    key: Arc<str>,
    mut reader: Box<dyn Read + Send>,
    screen: Arc<Mutex<Screen>>,
    last_output: Arc<Mutex<Instant>>,
    listener: Arc<dyn TerminalListener>,
) {
    let name = format!("pty-read-{key}");
    let _ = std::thread::Builder::new().name(name).spawn(move || {
        let mut parser: Processor = Processor::new();
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    {
                        let mut screen = screen.lock().expect("screen poisoned");
                        parser.advance(&mut *screen, &buffer[..read]);
                        listener.data(&key, &buffer[..read]);
                    }
                    *last_output.lock().expect("last output poisoned") = Instant::now();
                    listener.output(&key);
                }
            }
        }
    });
}
