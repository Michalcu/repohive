//! What helps to find out why something went wrong: a log file, a report of
//! every crash, and a diagnostic report the user can save and attach to an
//! issue. Nothing is sent anywhere.

use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use infrastructure::paths::AppPaths;
use tracing_subscriber::prelude::*;
use tracing_subscriber::{EnvFilter, fmt};

use crate::app::App;
use crate::util;

const LOG_FILE: &str = "repohive.log";
const OLD_LOG_FILE: &str = "repohive.old.log";
/// A log larger than this is moved aside at start.
const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
/// Lines of the log in a report.
const REPORT_LOG_LINES: usize = 400;
/// What the log file keeps unless `REPOHIVE_LOG` says otherwise.
const FILE_FILTER: &str = "warn,repohive=info,infrastructure=info,domain=info,protocol=info";

pub fn log_dir(paths: &AppPaths) -> PathBuf {
    paths.root.join("logs")
}

fn open_log(dir: &Path) -> Option<File> {
    fs::create_dir_all(dir).ok()?;
    let path = dir.join(LOG_FILE);
    if fs::metadata(&path).is_ok_and(|meta| meta.len() > MAX_LOG_BYTES) {
        let _ = fs::rename(&path, dir.join(OLD_LOG_FILE));
    }
    OpenOptions::new().create(true).append(true).open(path).ok()
}

/// Logs to stderr (`REPOHIVE_LOG`, warnings by default) and to the log file
/// in the configuration folder, and records crashes there.
pub fn init(paths: Option<&AppPaths>) {
    let dir = paths.map(log_dir);
    let stderr_filter =
        EnvFilter::try_from_env("REPOHIVE_LOG").unwrap_or_else(|_| EnvFilter::new("warn"));
    let file_filter =
        EnvFilter::try_from_env("REPOHIVE_LOG").unwrap_or_else(|_| EnvFilter::new(FILE_FILTER));
    let file_layer = dir.as_deref().and_then(open_log).map(|file| {
        fmt::layer()
            .with_ansi(false)
            .with_writer(Mutex::new(file))
            .with_filter(file_filter)
    });
    tracing_subscriber::registry()
        .with(
            fmt::layer()
                .with_writer(std::io::stderr)
                .with_filter(stderr_filter),
        )
        .with(file_layer)
        .init();
    tracing::info!(
        version = util::CURRENT_VERSION,
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        "RepoHive started"
    );
    if let Some(dir) = dir {
        record_crashes(dir);
    }
}

fn stamp() -> String {
    chrono::Local::now().format("%Y%m%d-%H%M%S").to_string()
}

/// Writes every panic with its backtrace into `crash-<time>.txt` and the log.
fn record_crashes(dir: PathBuf) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        let thread = std::thread::current();
        let text = format!(
            "RepoHive {} ({} {})\nthread: {}\n{info}\n\n{backtrace}\n",
            util::CURRENT_VERSION,
            std::env::consts::OS,
            std::env::consts::ARCH,
            thread.name().unwrap_or("unnamed"),
        );
        tracing::error!("crash: {info}");
        let _ = fs::create_dir_all(&dir);
        // Appended: a panic often causes others within the same second
        // (a poisoned lock), and the first one is the cause.
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(format!("crash-{}.txt", stamp())))
        {
            let _ = std::io::Write::write_all(&mut file, text.as_bytes());
        }
        previous(info);
    }));
}

fn last_lines(path: &Path, count: usize) -> Vec<String> {
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let lines: Vec<String> = BufReader::new(file).lines().map_while(Result::ok).collect();
    let start = lines.len().saturating_sub(count);
    lines[start..].to_vec()
}

fn crash_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("crash-") && name.ends_with(".txt"))
        })
        .collect();
    files.sort();
    files
}

fn system_name() -> String {
    #[cfg(target_os = "linux")]
    if let Ok(release) = fs::read_to_string("/etc/os-release")
        && let Some(name) = release
            .lines()
            .find_map(|line| line.strip_prefix("PRETTY_NAME="))
    {
        return name.trim_matches('"').to_owned();
    }
    std::env::consts::OS.to_owned()
}

/// Where a program is found on `PATH`.
fn find_program(name: &str) -> Option<PathBuf> {
    if name.contains('/') || name.contains('\\') {
        return Path::new(name).exists().then(|| name.into());
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).find_map(|dir| {
        let candidates = if cfg!(windows) {
            vec![
                dir.join(format!("{name}.exe")),
                dir.join(format!("{name}.cmd")),
            ]
        } else {
            vec![dir.join(name)]
        };
        candidates.into_iter().find(|candidate| candidate.is_file())
    })
}

/// The text of a diagnostic report.
pub fn report(app: &App) -> String {
    let mut out = String::new();
    let config = app.config();
    let dir = log_dir(&app.paths);
    let _ = writeln!(out, "RepoHive diagnostic report");
    let _ = writeln!(out, "created: {}", chrono::Local::now().to_rfc3339());
    let _ = writeln!(out, "version: {}", util::CURRENT_VERSION);
    let _ = writeln!(
        out,
        "system: {} ({} {})",
        system_name(),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    for variable in [
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_TYPE",
        "WAYLAND_DISPLAY",
        "DISPLAY",
        "LANG",
        "SHELL",
        "TERM",
        "SLINT_BACKEND",
        "REPOHIVE_LOG",
    ] {
        if let Ok(value) = std::env::var(variable) {
            let _ = writeln!(out, "{variable}: {value}");
        }
    }
    let _ = writeln!(out, "configuration folder: {}", app.paths.root.display());
    let _ = writeln!(out, "Claude Code folder: {}", app.claude_config.display());
    let program = config.command.split_whitespace().next().unwrap_or_default();
    let found = find_program(program)
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "not found on PATH of the app".to_owned());
    let _ = writeln!(out, "session command: {} ({found})", config.command);
    let (code, detail) = crate::updates_ui::status(app);
    let _ = writeln!(out, "update status: {code} {detail}");

    let _ = writeln!(out, "\n== open workspaces");
    for workspace in app.workspaces.borrow().values() {
        let place = match workspace.remote() {
            Some(remote) => format!("remote on {}", remote.host),
            None => "local".to_owned(),
        };
        let mut statuses: Vec<String> = workspace
            .statuses()
            .iter()
            .map(|status| format!("{status:?}"))
            .collect();
        statuses.sort();
        let _ = writeln!(
            out,
            "{} ({place}): {} sessions [{}]",
            workspace.id,
            statuses.len(),
            statuses.join(", ")
        );
    }

    let _ = writeln!(out, "\n== settings");
    let _ = writeln!(
        out,
        "{}",
        serde_json::to_string_pretty(&config).unwrap_or_default()
    );

    let crashes = crash_files(&dir);
    let _ = writeln!(out, "\n== crashes: {}", crashes.len());
    for crash in crashes.iter().rev().skip(1).take(10) {
        let _ = writeln!(out, "{}", crash.display());
    }
    if let Some(newest) = crashes.last() {
        let _ = writeln!(out, "newest: {}", newest.display());
        let _ = writeln!(out, "{}", fs::read_to_string(newest).unwrap_or_default());
    }

    let _ = writeln!(out, "\n== log (last {REPORT_LOG_LINES} lines)");
    let mut lines = last_lines(&dir.join(LOG_FILE), REPORT_LOG_LINES);
    if lines.len() < REPORT_LOG_LINES {
        let mut older = last_lines(&dir.join(OLD_LOG_FILE), REPORT_LOG_LINES - lines.len());
        older.append(&mut lines);
        lines = older;
    }
    for line in lines {
        let _ = writeln!(out, "{line}");
    }
    out
}

/// Saves a report into the log folder; returns its path.
pub fn save_report(app: &App) -> std::io::Result<PathBuf> {
    let dir = log_dir(&app.paths);
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("diagnostics-{}.txt", stamp()));
    fs::write(&path, report(app))?;
    tracing::info!(path = %path.display(), "diagnostic report saved");
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_lines_and_crash_files() {
        let dir = std::env::temp_dir().join(format!("repohive-diag-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let log: String = (0..10).map(|n| format!("line {n}\n")).collect();
        fs::write(dir.join(LOG_FILE), log).unwrap();
        assert_eq!(last_lines(&dir.join(LOG_FILE), 2), ["line 8", "line 9"]);
        assert!(last_lines(&dir.join("missing.log"), 2).is_empty());
        fs::write(dir.join("crash-20260101-000000.txt"), "a").unwrap();
        fs::write(dir.join("crash-20260102-000000.txt"), "b").unwrap();
        fs::write(dir.join("diagnostics-1.txt"), "c").unwrap();
        let crashes = crash_files(&dir);
        assert_eq!(crashes.len(), 2);
        assert!(crashes[1].ends_with("crash-20260102-000000.txt"));
        fs::remove_dir_all(&dir).unwrap();
    }
}
