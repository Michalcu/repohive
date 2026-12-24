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
    /// The user's interactive shell instead of `command`.
    pub shell: bool,
    pub cols: u16,
    pub rows: u16,
}

/// Builds the process to run. On Unix it runs through a login shell, because
/// an app started from a desktop environment does not inherit the PATH that
/// the user's shell profile sets up.
pub fn command_builder(spec: &StartSpec) -> CommandBuilder {
    let mut builder = if spec.shell {
        shell_builder()
    } else {
        platform_builder(spec)
    };
    builder.cwd(&spec.dir);
    builder.env("TERM", "xterm-256color");
    builder.env("COLORTERM", "truecolor");
    for (key, value) in &spec.env {
        builder.env(key, value);
    }
    builder
}

#[cfg(unix)]
fn user_shell() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|shell| shell.starts_with('/'))
        .unwrap_or_else(|| "/bin/sh".to_owned())
}

/// The user's shell for typing commands: a login shell, so that it sets up
/// the same environment as a terminal of the desktop would.
#[cfg(unix)]
fn shell_builder() -> CommandBuilder {
    let mut builder = CommandBuilder::new(user_shell());
    builder.arg("-l");
    builder.arg("-i");
    builder
}

#[cfg(windows)]
fn shell_builder() -> CommandBuilder {
    let powershell = std::env::var_os("SystemRoot")
        .map(|root| {
            std::path::Path::new(&root).join("System32\\WindowsPowerShell\\v1.0\\powershell.exe")
        })
        .filter(|path| path.is_file());
    match powershell {
        Some(path) => {
            let mut builder = CommandBuilder::new(path);
            builder.arg("-NoLogo");
            builder
        }
        None => {
            CommandBuilder::new(std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".to_owned()))
        }
    }
}

#[cfg(unix)]
fn platform_builder(spec: &StartSpec) -> CommandBuilder {
    let shell = user_shell();
    let mut builder = CommandBuilder::new(shell);
    builder.arg("-l");
    builder.arg("-c");
    // "$@" holds the app's arguments; $0 is a placeholder name.
    builder.arg(format!("exec {} \"$@\"", spec.command.trim()));
    builder.arg("repohive-session");
    builder.args(&spec.args);
    builder
}

/// The command runs without cmd.exe when it is a program, so that its
/// arguments reach it exactly (portable-pty quotes each argument for the
/// usual parsing of programs, which cmd.exe does not follow). A `.cmd` or
/// `.bat` wrapper (npm installs claude as claude.cmd) runs through
/// `cmd /C call`, which keeps quoted arguments together; anything not found
/// goes to cmd.exe too, which then says so in the terminal.
#[cfg(windows)]
fn platform_builder(spec: &StartSpec) -> CommandBuilder {
    let mut words = split_windows_command(&spec.command);
    if words.is_empty() {
        words.push("claude".to_owned());
    }
    let program = resolve_windows_program(&words[0], &spec.dir);
    let batch = program.as_ref().is_some_and(|path| {
        path.extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
    });
    let rest = words[1..].iter().chain(spec.args.iter());
    match program {
        Some(program) if !batch => {
            let mut builder = CommandBuilder::new(program);
            builder.args(rest);
            builder
        }
        program => {
            let mut builder = CommandBuilder::new(
                std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".to_owned()),
            );
            builder.args(["/D", "/C", "call"]);
            let first = program.map_or_else(
                || words[0].clone(),
                |path| path.to_string_lossy().into_owned(),
            );
            builder.arg(cmd_word(&first));
            for arg in rest {
                builder.arg(cmd_word(arg));
            }
            builder
        }
    }
}

/// A word for cmd.exe: one that portable-pty quotes (it has white space or
/// a quote) is safe inside the quotes; without them, cmd's own characters
/// are escaped.
#[cfg(any(windows, test))]
fn cmd_word(word: &str) -> String {
    if word.is_empty() || word.contains([' ', '\t', '"']) {
        return word.to_owned();
    }
    let mut escaped = String::with_capacity(word.len());
    for c in word.chars() {
        if matches!(c, '&' | '|' | '<' | '>' | '^' | '(' | ')') {
            escaped.push('^');
        }
        escaped.push(c);
    }
    escaped
}

/// Splits a command as the user typed it: words apart at white space,
/// double quotes keep a word together and are removed.
#[cfg(any(windows, test))]
fn split_windows_command(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    let mut any = false;
    for c in command.trim().chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            ' ' | '\t' if !quoted => {
                if any {
                    words.push(std::mem::take(&mut word));
                    any = false;
                }
            }
            c => {
                word.push(c);
                any = true;
            }
        }
    }
    if any {
        words.push(word);
    }
    words
}

/// The file a program name stands for, as cmd.exe would find it: a path
/// (with or without its extension), or a name looked up in the folder and
/// in PATH with the extensions of PATHEXT.
#[cfg(windows)]
fn resolve_windows_program(name: &str, dir: &std::path::Path) -> Option<std::path::PathBuf> {
    use std::path::{Path, PathBuf};
    let extensions: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned())
        .split(';')
        .filter(|ext| !ext.is_empty())
        .map(str::to_owned)
        .collect();
    let candidates = |base: PathBuf| -> Option<PathBuf> {
        if base.extension().is_some() && base.is_file() {
            return Some(base);
        }
        extensions.iter().find_map(|ext| {
            let mut with = base.clone().into_os_string();
            with.push(ext);
            let with = PathBuf::from(with);
            with.is_file().then_some(with)
        })
    };
    if name.contains(['\\', '/', ':']) {
        let path = Path::new(name);
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            dir.join(path)
        };
        return candidates(path);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|folder| !folder.as_os_str().is_empty())
        .find_map(|folder| candidates(folder.join(name)))
}

#[cfg(test)]
mod split_tests {
    use super::*;

    #[test]
    fn windows_commands_split_into_words() {
        assert_eq!(split_windows_command("claude"), ["claude"]);
        assert_eq!(
            split_windows_command(r#"  "C:\Program Files\claude\claude.exe"  --model opus "#),
            [r"C:\Program Files\claude\claude.exe", "--model", "opus"]
        );
        assert_eq!(
            split_windows_command(r#"powershell -File "C:\a b\fake.ps1" """#),
            ["powershell", "-File", r"C:\a b\fake.ps1", ""]
        );
        assert!(split_windows_command("   ").is_empty());
    }

    #[test]
    fn cmd_words_are_escaped_unless_quoted() {
        assert_eq!(cmd_word(r"C:\R&D\s.json"), r"C:\R^&D\s.json");
        assert_eq!(cmd_word(r"C:\R&D x\s.json"), r"C:\R&D x\s.json");
        assert_eq!(cmd_word("--settings"), "--settings");
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    fn argv_of(command: &str, args: &[&str]) -> Vec<String> {
        let spec = StartSpec {
            command: command.into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            env: vec![],
            dir: std::env::temp_dir(),
            shell: false,
            cols: 80,
            rows: 24,
        };
        command_builder(&spec)
            .get_argv()
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn programs_run_without_cmd_and_get_their_arguments_whole() {
        let argv = argv_of(
            "powershell -NoProfile",
            &["--settings", r"C:\Users\Jan Novák\s.json"],
        );
        assert!(
            argv[0].to_ascii_lowercase().ends_with("powershell.exe"),
            "{argv:?}"
        );
        assert_eq!(
            argv[1..],
            ["-NoProfile", "--settings", r"C:\Users\Jan Novák\s.json"]
        );
    }

    #[test]
    fn wrappers_and_unknown_programs_go_through_cmd() {
        let dir = std::env::temp_dir().join(format!("rh-wrapper {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wrapper = dir.join("claude.cmd");
        std::fs::write(&wrapper, "@echo off\r\n").unwrap();
        let path = wrapper.to_string_lossy().to_lowercase();
        let mut argv = argv_of(&format!("\"{}\"", dir.join("claude").display()), &["a b"]);
        // PATHEXT names the extensions in capitals.
        argv[4] = argv[4].to_lowercase();
        assert_eq!(argv[1..], ["/D", "/C", "call", path.as_str(), "a b"]);
        let argv = argv_of("no-such-program-here --x", &[]);
        assert_eq!(
            argv[1..],
            ["/D", "/C", "call", "no-such-program-here", "--x"]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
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
            shell: false,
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

    #[test]
    fn shell_is_an_interactive_login_shell() {
        let spec = StartSpec {
            command: "ignored".into(),
            args: vec!["ignored".into()],
            env: vec![],
            dir: "/tmp".into(),
            shell: true,
            cols: 80,
            rows: 24,
        };
        let argv: Vec<String> = command_builder(&spec)
            .get_argv()
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(argv[0].starts_with('/'), "{argv:?}");
        assert_eq!(argv[1..], ["-l", "-i"]);
    }
}
