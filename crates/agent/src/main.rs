//! `repohive-agent`: runs RepoHive sessions on a computer reached over SSH.
//!
//!   repohive-agent connect --nonce N   what the client runs over SSH
//!   repohive-agent daemon              the long-running part (started by connect)
//!   repohive-agent version

#[cfg(unix)]
mod connect;
#[cfg(unix)]
mod daemon;
#[cfg(unix)]
mod host;
#[cfg(unix)]
mod paths;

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
