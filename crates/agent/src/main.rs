//! `repohive-agent`: runs RepoHive sessions on a computer reached over SSH.
//!
//!   repohive-agent connect --nonce N   what the client runs over SSH
//!   repohive-agent daemon              the long-running part (started by connect)
//!   repohive-agent hook W K            a hook of a session (run by Claude Code)
//!   repohive-agent statusline W K      the status line of a session
//!   repohive-agent version

#[cfg(unix)]
mod connect;
#[cfg(unix)]
mod daemon;
#[cfg(unix)]
mod host;
#[cfg(unix)]
mod images;
#[cfg(unix)]
mod paths;
#[cfg(unix)]
mod report;
#[cfg(unix)]
mod uploads;
#[cfg(unix)]
mod workspaces;

/// A line in the agent's log (its standard error, which `connect` points at
/// the log file). Never terminal content.
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {
        eprintln!("{} {}", std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0), format!($($arg)*))
    };
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let result: anyhow::Result<()> = match words.as_slice() {
        ["version"] => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        #[cfg(unix)]
        ["connect", "--nonce", nonce] => connect::run(nonce),
        #[cfg(unix)]
        ["daemon"] => daemon::run(),
        // Claude Code runs these; they never fail and print nothing.
        #[cfg(unix)]
        ["hook", workspace, key] => {
            report::run(report::Kind::Hook, workspace, key);
            Ok(())
        }
        #[cfg(unix)]
        ["statusline", workspace, key] => {
            report::run(report::Kind::StatusLine, workspace, key);
            Ok(())
        }
        _ => {
            eprintln!("usage: repohive-agent connect --nonce N | daemon | version");
            std::process::exit(2);
        }
    };
    if let Err(error) = result {
        eprintln!("repohive-agent: {error:#}");
        std::process::exit(1);
    }
}
