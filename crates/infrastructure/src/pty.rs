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
    #[cfg(windows)]
    keep_process_environment(&mut builder);
    builder.cwd(&spec.dir);
    builder.env("TERM", "xterm-256color");
    builder.env("COLORTERM", "truecolor");
    for (key, value) in &spec.env {
        builder.env(key, value);
    }
    builder
}

/// portable-pty starts Windows programs with the variables from the
/// registry over this process's own: a `CLAUDE_CONFIG_DIR` RepoHive was
/// started with would not reach Claude Code, while RepoHive reads Claude's
/// files from it. This process's variables win; PATH keeps its folders and
/// gains those the registry added since (a program installed meanwhile).
#[cfg(windows)]
fn keep_process_environment(builder: &mut CommandBuilder) {
    let registry_path = builder.get_env("PATH").map(std::ffi::OsStr::to_os_string);
    for (key, value) in std::env::vars_os() {
        if !key.eq_ignore_ascii_case("PATH") {
            builder.env(key, value);
        }
    }
    let own: Vec<std::path::PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    let added = registry_path
        .iter()
        .flat_map(std::env::split_paths)
        .filter(|folder| {
            !own.iter()
                .any(|known| known.as_os_str().eq_ignore_ascii_case(folder.as_os_str()))
        })
        .collect::<Vec<_>>();
    if let Ok(path) = std::env::join_paths(own.iter().chain(added.iter())) {
        builder.env("PATH", path);
    }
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

/// PowerShell 7 when it is installed (it is what the user opens), else the
/// Windows PowerShell every Windows has, else cmd.exe.
#[cfg(windows)]
fn shell_builder() -> CommandBuilder {
    let windows_powershell = || {
        std::env::var_os("SystemRoot")
            .map(|root| {
                std::path::Path::new(&root)
                    .join("System32\\WindowsPowerShell\\v1.0\\powershell.exe")
            })
            .filter(|path| path.is_file())
    };
    let powershell = resolve_windows_program("pwsh", std::path::Path::new("."))
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        })
        .or_else(windows_powershell);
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

/// How a login shell is told to run a program with the app's arguments.
#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
enum ShellKind {
    /// sh, bash, zsh and the like: the arguments are "$@".
    Posix,
    /// fish: the arguments are $argv, after `--`.
    Fish,
}

/// The kind of a shell by its file name; `None` for shells whose syntax the
/// app does not know (nushell, xonsh, csh, …).
#[cfg(unix)]
fn shell_kind(shell: &str) -> Option<ShellKind> {
    let name = std::path::Path::new(shell).file_name()?.to_str()?;
    match name {
        "fish" => Some(ShellKind::Fish),
        "sh" | "bash" | "rbash" | "zsh" | "dash" | "ash" | "ksh" | "mksh" | "oksh" | "pdksh"
        | "loksh" | "yash" | "posh" | "busybox" => Some(ShellKind::Posix),
        _ => None,
    }
}

/// The program runs through the user's login shell, so that it gets the
/// PATH and variables a terminal would. A shell of unknown syntax is
/// replaced by /bin/sh, which still reads the login profile.
#[cfg(unix)]
fn platform_builder(spec: &StartSpec) -> CommandBuilder {
    login_builder(user_shell(), spec)
}

#[cfg(unix)]
fn login_builder(shell: String, spec: &StartSpec) -> CommandBuilder {
    let (shell, kind) = match shell_kind(&shell) {
        Some(kind) => (shell, kind),
        None => ("/bin/sh".to_owned(), ShellKind::Posix),
    };
    let mut builder = CommandBuilder::new(shell);
    builder.arg("-l");
    builder.arg("-c");
    match kind {
        ShellKind::Posix => {
            // "$@" holds the app's arguments; $0 is a placeholder name.
            builder.arg(format!("exec {} \"$@\"", spec.command.trim()));
            builder.arg("repohive-session");
        }
        ShellKind::Fish => {
            // fish passes what follows `--` to the command as $argv.
            builder.arg(format!("exec {} $argv", spec.command.trim()));
            builder.arg("--");
        }
    }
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
    let on_path = std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .filter(|folder| !folder.as_os_str().is_empty())
            .find_map(|folder| candidates(folder.join(name)))
    });
    // Claude Code's own installer puts claude.exe in ~\.local\bin and leaves
    // PATH to the user.
    on_path.or_else(|| {
        let home = std::env::var_os("USERPROFILE")?;
        candidates(Path::new(&home).join(".local").join("bin").join(name))
    })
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
    fn this_process_environment_wins_over_the_registry() {
        // SAFETY: the tests of this module run one at a time on Windows
        // (scripts/windows-tests.sh) and no other thread reads it.
        unsafe { std::env::set_var("REPOHIVE_PTY_TEST", "process") };
        let spec = StartSpec {
            command: "cmd".into(),
            args: vec![],
            env: vec![],
            dir: std::env::temp_dir(),
            shell: false,
            cols: 80,
            rows: 24,
        };
        let builder = command_builder(&spec);
        assert_eq!(
            builder.get_env("REPOHIVE_PTY_TEST"),
            Some(std::ffi::OsStr::new("process"))
        );
        let path = builder
            .get_env("PATH")
            .unwrap()
            .to_string_lossy()
            .to_lowercase();
        let own = std::env::var("PATH").unwrap().to_lowercase();
        let first = own.split(';').next().unwrap();
        assert!(path.starts_with(first), "{path}");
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
    fn each_login_shell_gets_the_arguments_in_its_own_syntax() {
        let spec = StartSpec {
            command: "claude".into(),
            args: vec!["--settings".into(), "/tmp/a b/settings.json".into()],
            env: vec![],
            dir: "/tmp".into(),
            shell: false,
            cols: 80,
            rows: 24,
        };
        let argv = |shell: &str| -> Vec<String> {
            login_builder(shell.to_owned(), &spec)
                .get_argv()
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(
            argv("/usr/bin/zsh"),
            [
                "/usr/bin/zsh",
                "-l",
                "-c",
                "exec claude \"$@\"",
                "repohive-session",
                "--settings",
                "/tmp/a b/settings.json"
            ]
        );
        assert_eq!(
            argv("/usr/bin/fish"),
            [
                "/usr/bin/fish",
                "-l",
                "-c",
                "exec claude $argv",
                "--",
                "--settings",
                "/tmp/a b/settings.json"
            ]
        );
        // A shell of unknown syntax: /bin/sh reads the profile instead.
        assert_eq!(
            argv("/usr/bin/nu")[..4],
            ["/bin/sh", "-l", "-c", "exec claude \"$@\""]
        );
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
