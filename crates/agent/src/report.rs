//! `repohive-agent hook` and `repohive-agent statusline`: what Claude Code
//! runs for a session's hooks and status line. They pass the JSON on
//! standard input to the daemon and print nothing; whatever happens, they
//! end quickly and successfully, so that a session is never held up.

use std::io::{BufReader, Read, Write};
use std::time::Duration;

use protocol::{ClientMessage, Frame, Request, read_frame, write_frame};

use crate::daemon::read_greeting;
use crate::paths::AgentPaths;

const MAX_INPUT: u64 = 4 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(3);

pub enum Kind {
    Hook,
    StatusLine,
}

pub fn run(kind: Kind, workspace: &str, key: &str) {
    let mut payload = String::new();
    if std::io::stdin()
        .lock()
        .take(MAX_INPUT)
        .read_to_string(&mut payload)
        .is_err()
    {
        return;
    }
    // A byte order mark, which Windows programs like to put first, is not
    // JSON.
    let payload = payload.trim_start_matches('\u{feff}').to_owned();
    if let Err(error) = send(kind, workspace, key, payload) {
        // Into the agent's log, so that a hook that never arrives can be
        // told apart from one the agent ignored.
        if let Ok(paths) = AgentPaths::resolve()
            && let Ok(mut log) = crate::paths::private_file().append(true).open(&paths.log)
        {
            let _ = writeln!(log, "a hook could not reach the agent: {error:#}");
        }
    }
}

fn send(kind: Kind, workspace: &str, key: &str, payload: String) -> anyhow::Result<()> {
    let paths = AgentPaths::resolve()?;
    // No daemon, nobody to tell: the hook must not start one.
    let stream = crate::ipc::connect(&paths)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    read_greeting(&mut reader)?;
    let (workspace, key) = (workspace.to_owned(), key.to_owned());
    let request = match kind {
        Kind::Hook => Request::Hook {
            workspace,
            key,
            payload,
        },
        Kind::StatusLine => Request::StatusLine {
            workspace,
            key,
            payload,
        },
    };
    let mut writer = stream;
    write_frame(
        &mut writer,
        &Frame::control(&ClientMessage::Request { id: 1, request }),
    )?;
    writer.flush()?;
    // Wait for the answer, so that the daemon has the event before Claude
    // Code goes on.
    let _ = read_frame(&mut reader);
    Ok(())
}
