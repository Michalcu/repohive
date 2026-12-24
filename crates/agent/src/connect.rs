//! `repohive-agent connect`: what SSH runs. It starts the daemon if none
//! runs, prints the handshake and then passes bytes between its standard
//! input and output and the daemon's socket. When the connection drops only
//! this process ends; the daemon and its terminals keep running.

use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use protocol::Handshake;

use crate::daemon::read_greeting;
use crate::ipc::{self, Stream};
use crate::paths::{AgentPaths, private_file};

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

fn connect_or_start(paths: &AgentPaths) -> anyhow::Result<Stream> {
    if let Ok(stream) = ipc::connect(paths) {
        return Ok(stream);
    }
    start_daemon(paths)?;
    let started = Instant::now();
    loop {
        match ipc::connect(paths) {
            Ok(stream) => return Ok(stream),
            Err(error) if started.elapsed() > Duration::from_secs(10) => {
                return Err(error).context("the agent did not start; see its log");
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

fn open_log(paths: &AgentPaths) -> anyhow::Result<File> {
    private_file()
        .append(true)
        .open(&paths.log)
        .context("could not open the agent log")
}

fn daemon_command(paths: &AgentPaths) -> anyhow::Result<Command> {
    let executable = std::env::current_exe().context("the agent's own path is unknown")?;
    let mut command = Command::new(executable);
    command
        .arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(open_log(paths)?);
    Ok(command)
}

#[cfg(unix)]
fn start_daemon(paths: &AgentPaths) -> anyhow::Result<()> {
    use std::os::unix::process::CommandExt;
    let mut command = daemon_command(paths)?;
    // SAFETY: setsid is async-signal-safe; the daemon gets a session of its
    // own and is not ended together with the SSH session.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    command.spawn().context("could not start the agent")?;
    Ok(())
}

/// OpenSSH for Windows puts what a session runs into a job that it ends
/// with the session; the daemon breaks away from it. Where the job does not
/// allow that, the daemon runs inside it and ends with the connection.
#[cfg(windows)]
fn start_daemon(paths: &AgentPaths) -> anyhow::Result<()> {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let flags = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    let broke_away = daemon_command(paths)?
        .creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB)
        .spawn();
    if let Err(error) = broke_away {
        if let Ok(mut log) = open_log(paths) {
            let _ = writeln!(
                log,
                "could not start the agent outside the SSH session ({error}); \
                 it ends with the connection"
            );
        }
        daemon_command(paths)?
            .creation_flags(flags)
            .spawn()
            .context("could not start the agent")?;
    }
    Ok(())
}
