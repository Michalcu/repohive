//! Building the command line of a session process.

use std::path::PathBuf;

use portable_pty::CommandBuilder;

/// What to start in a terminal.
#[derive(Debug, Clone)]
pub struct StartSpec {
    /// The command as the user configured it, in the syntax of their shell
    /// (it may hold a wrapper with its own arguments).
    pub command: String,
    /// Arguments added by the app; passed as separate words, never parsed.
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub dir: PathBuf,
    pub cols: u16,
    pub rows: u16,
}

/// Builds the process to run. On Unix it runs through a login shell, because
/// an app started from a desktop environment does not inherit the PATH that
/// the user's shell profile sets up.
pub fn command_builder(spec: &StartSpec) -> CommandBuilder {
    let mut builder = platform_builder(spec);
    builder.cwd(&spec.dir);
    builder.env("TERM", "xterm-256color");
    builder.env("COLORTERM", "truecolor");
    for (key, value) in &spec.env {
        builder.env(key, value);
    }
    builder
}

#[cfg(unix)]
fn platform_builder(spec: &StartSpec) -> CommandBuilder {
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|shell| !shell.trim().is_empty())
        .unwrap_or_else(|| "/bin/sh".to_owned());
    let mut builder = CommandBuilder::new(shell);
    builder.arg("-l");
    builder.arg("-c");
    // "$@" holds the app's arguments; $0 is a placeholder name.
    builder.arg(format!("exec {} \"$@\"", spec.command.trim()));
    builder.arg("repohive-session");
    builder.args(&spec.args);
    builder
}

#[cfg(windows)]
fn platform_builder(spec: &StartSpec) -> CommandBuilder {
    // cmd resolves .cmd and .exe wrappers (npm installs claude as claude.cmd).
    let mut line = spec.command.trim().to_owned();
    for arg in &spec.args {
        line.push(' ');
        line.push_str(&quote_windows(arg));
    }
    let mut builder = CommandBuilder::new("cmd.exe");
    builder.arg("/C");
    builder.arg(line);
    builder
}

#[cfg(windows)]
fn quote_windows(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"', '&', '|', '<', '>', '^']) {
        return arg.to_owned();
    }
    format!("\"{}\"", arg.replace('"', "\\\""))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn unix_command_runs_through_login_shell_with_separate_args() {
        let spec = StartSpec {
            command: "claude".into(),
            args: vec!["--settings".into(), "/tmp/a b/settings.json".into()],
            env: vec![],
            dir: "/tmp".into(),
            cols: 80,
            rows: 24,
        };
        let argv: Vec<String> = command_builder(&spec)
            .get_argv()
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(argv[1..4], ["-l", "-c", "exec claude \"$@\""]);
        assert_eq!(argv[5..], ["--settings", "/tmp/a b/settings.json"]);
    }
}
