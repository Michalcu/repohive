//! `repohive-agent connect`: what SSH runs. It starts the daemon if none
//! runs, prints the handshake and then passes bytes between its standard
//! input and output and the daemon's socket. When the connection drops only
//! this process ends; the daemon and its terminals keep running.

use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use protocol::Handshake;

use crate::daemon::read_greeting;
use crate::paths::AgentPaths;

pub fn run(nonce: &str) -> anyhow::Result<()> {
    if nonce.is_empty() || nonce.len() > 64 || !nonce.chars().all(|c| c.is_ascii_alphanumeric()) {
        bail!("the nonce must be 1 to 64 letters or digits");
    }
    let paths = AgentPaths::resolve()?;
    paths.prepare()?;
    let stream = connect_or_start(&paths)?;
    let mut from_daemon = BufReader::new(stream.try_clone()?);
    let (agent_version, min_protocol, max_protocol) = read_greeting(&mut from_daemon)?;
    let handshake = Handshake {
        nonce: nonce.to_owned(),
        agent_version,
        min_protocol,
        max_protocol,
    };
    let mut stdout = io::stdout().lock();
    stdout.write_all(handshake.line().as_bytes())?;
    stdout.flush()?;

    let mut to_daemon = stream.try_clone()?;
    std::thread::Builder::new()
        .name("stdin".into())
        .spawn(move || {
            let mut stdin = io::stdin().lock();
            let _ = copy_flushing(&mut stdin, &mut to_daemon);
            let _ = to_daemon.shutdown(std::net::Shutdown::Write);
        })?;
    copy_flushing(&mut from_daemon, &mut stdout)?;
    Ok(())
}

/// Copies until the end of `from`, flushing after every read: terminal
/// output must not wait in a buffer.
fn copy_flushing(from: &mut impl Read, to: &mut impl Write) -> io::Result<()> {
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = match from.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        to.write_all(&buffer[..read])?;
        to.flush()?;
    }
}

fn connect_or_start(paths: &AgentPaths) -> anyhow::Result<UnixStream> {
    if let Ok(stream) = UnixStream::connect(&paths.socket) {
        return Ok(stream);
    }
    let log = File::options()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&paths.log)
        .context("could not open the agent log")?;
    let executable = std::env::current_exe().context("the agent's own path is unknown")?;
    let mut command = Command::new(executable);
    command
        .arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    // SAFETY: setsid is async-signal-safe; the daemon gets a session of its
    // own and is not ended together with the SSH session.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    command.spawn().context("could not start the agent")?;
    let started = Instant::now();
    loop {
        match UnixStream::connect(&paths.socket) {
            Ok(stream) => return Ok(stream),
            Err(error) if started.elapsed() > Duration::from_secs(10) => {
                return Err(error).context("the agent did not start; see its log");
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}
