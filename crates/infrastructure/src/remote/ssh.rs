//! Reaching the agent over the system's OpenSSH client.
//!
//! Every connection runs `ssh` with options that keep it a plain pipe:
//! no TTY, no forwarding (a root user on the server could otherwise use the
//! local ssh-agent), and nothing from `RemoteCommand` or `LocalCommand` in
//! the user's configuration. Host keys are checked as the user configured;
//! an unknown key is confirmed by the user through the askpass dialog.
//!
//! The agent is installed in `~/.local/share/repohive-agent/<version>-<os>-
//! <arch>/` (the OS and architecture keep computers apart that share a home
//! folder), uploaded when it is missing or differs, and checked by SHA-256.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, bail};
use sha2::{Digest, Sha256};

/// Where an SSH connection goes: what the user typed, e.g. `build-box`
/// (from `~/.ssh/config`) or `dev@10.0.0.5:2222`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshTarget {
    pub destination: String,
    pub port: Option<u16>,
}

impl SshTarget {
    /// Accepts `[user@]host[:port]`; refuses anything that ssh could take
    /// for an option or that holds characters a host name never has.
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let text = text.trim();
        if text.is_empty() {
            bail!("enter a host");
        }
        if text.starts_with('-') {
            bail!("a host cannot start with '-'");
        }
        let allowed = |c: char| c.is_ascii_alphanumeric() || ".-_@:[]%".contains(c);
        if let Some(bad) = text.chars().find(|c| !allowed(*c)) {
            bail!("a host cannot contain {bad:?}");
        }
        // host:port, but not an IPv6 address without brackets.
        if let Some((destination, port)) = text.rsplit_once(':')
            && !destination.contains(':')
            && let Ok(port) = port.parse::<u16>()
        {
            return Ok(Self {
                destination: destination.to_owned(),
                port: Some(port),
            });
        }
        let destination = text.trim_start_matches('[').trim_end_matches(']');
        Ok(Self {
            destination: destination.to_owned(),
            port: None,
        })
    }

    pub fn label(&self) -> String {
        match self.port {
            Some(port) => format!("{}:{port}", self.destination),
            None => self.destination.clone(),
        }
    }
}

/// How `ssh` is run.
#[derive(Debug, Clone, Default)]
pub struct SshOptions {
    /// The program that asks for passwords and confirms host keys.
    pub askpass: Option<PathBuf>,
    /// A private folder for the connection-sharing socket, so that the
    /// password is asked for once per host. Unused on Windows.
    pub control_dir: Option<PathBuf>,
    /// Extra `-F` file (tests).
    pub config_file: Option<PathBuf>,
}

/// `ssh … destination remote_command`.
pub fn ssh_command(target: &SshTarget, options: &SshOptions, remote_command: &str) -> Command {
    let mut command = Command::new("ssh");
    if let Some(config) = &options.config_file {
        command.arg("-F").arg(config);
    }
    command.arg("-T");
    for option in [
        "ServerAliveInterval=15",
        "ServerAliveCountMax=3",
        "ConnectTimeout=20",
        "ForwardAgent=no",
        "ForwardX11=no",
        "ClearAllForwardings=yes",
        "RemoteCommand=none",
        "RequestTTY=no",
        "PermitLocalCommand=no",
        "LogLevel=ERROR",
    ] {
        command.arg("-o").arg(option);
    }
    if let Some(dir) = &options.control_dir
        && !cfg!(windows)
    {
        command
            .arg("-o")
            .arg("ControlMaster=auto")
            .arg("-o")
            .arg(format!("ControlPath={}/%C", dir.display()))
            .arg("-o")
            .arg("ControlPersist=120");
    }
    if let Some(port) = target.port {
        command.arg("-p").arg(port.to_string());
    }
    if let Some(askpass) = &options.askpass {
        command
            .env("SSH_ASKPASS", askpass)
            .env("SSH_ASKPASS_REQUIRE", "force")
            // The dialog names the host the question comes from; RepoHive
            // also recognizes its askpass mode by it.
            .env("REPOHIVE_ASKPASS_HOST", target.label());
    }
    command
        .arg("--")
        .arg(&target.destination)
        .arg(remote_command);
    command
}

/// Host names from the user's `~/.ssh/config` (without patterns), to offer
/// when connecting.
pub fn config_hosts() -> Vec<String> {
    let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) else {
        return Vec::new();
    };
    let text =
        std::fs::read_to_string(Path::new(&home).join(".ssh").join("config")).unwrap_or_default();
    parse_config_hosts(&text)
}

fn parse_config_hosts(text: &str) -> Vec<String> {
    let mut hosts: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let Some((keyword, rest)) = line.split_once(|c: char| c.is_whitespace() || c == '=') else {
            continue;
        };
        if !keyword.eq_ignore_ascii_case("host") {
            continue;
        }
        for name in rest.split_whitespace() {
            let name = name.trim_matches('"');
            if !name.contains(['*', '?', '!'])
                && !hosts.iter().any(|h| h == name)
                && SshTarget::parse(name).is_ok()
            {
                hosts.push(name.to_owned());
            }
        }
    }
    hosts.truncate(200);
    hosts
}

/// The Rust target whose agent runs on `uname -s` / `uname -m`.
pub fn agent_target(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("Linux", "x86_64" | "amd64") => Some("x86_64-unknown-linux-musl"),
        ("Linux", "aarch64" | "arm64") => Some("aarch64-unknown-linux-musl"),
        _ => None,
    }
}

/// The agent binary for `target` that ships with the app.
pub fn find_agent(target: &str) -> Option<PathBuf> {
    let name = "repohive-agent";
    let mut candidates = Vec::new();
    // A folder of agents, or a cargo target folder.
    if let Some(dir) = std::env::var_os("REPOHIVE_AGENT_DIR").map(PathBuf::from) {
        candidates.push(dir.join(target).join(name));
        candidates.push(dir.join(target).join("release").join(name));
    }
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        candidates.push(dir.join("agents").join(target).join(name));
        candidates.push(dir.join("../lib/repohive/agents").join(target).join(name));
    }
    candidates.push(
        PathBuf::from("/usr/lib/repohive/agents")
            .join(target)
            .join(name),
    );
    if cfg!(debug_assertions) {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        candidates.push(workspace.join(target).join("release").join(name));
    }
    candidates.into_iter().find(|path| path.is_file())
}

pub fn sha256_file(path: &Path) -> anyhow::Result<String> {
    let bytes =
        std::fs::read(path).with_context(|| format!("could not read {}", path.display()))?;
    Ok(hex(&Sha256::digest(&bytes)))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A random value of letters and digits.
pub fn nonce() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Stages of getting the agent ready, for the progress shown to the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Checking,
    Uploading,
    Starting,
}

/// What `probe` found on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Probe {
    os: String,
    arch: String,
    hash: Option<String>,
}

fn install_dir(version: &str, os: &str, arch: &str) -> String {
    format!("$HOME/.local/share/repohive-agent/{version}-{os}-{arch}")
}

/// The script that reports the computer and the installed agent's hash.
fn probe_script(version: &str, marker: &str) -> String {
    format!(
        "os=$(uname -s); arch=$(uname -m); f=\"{dir}/repohive-agent\"; h=-; \
         if [ -f \"$f\" ]; then h=$(sha256sum \"$f\" 2>/dev/null || shasum -a 256 \"$f\" 2>/dev/null); h=${{h%% *}}; fi; \
         echo \"{marker} $os $arch ${{h:--}}\"",
        dir = install_dir(version, "$os", "$arch"),
    )
}

/// `sh -c '<script>'`; the scripts hold no single quotes.
fn in_sh(script: &str) -> String {
    debug_assert!(!script.contains('\''));
    format!("sh -c '{script}'")
}

fn parse_probe(output: &str, marker: &str) -> Option<Probe> {
    let line = output.lines().find(|line| line.starts_with(marker))?;
    let words: Vec<&str> = line[marker.len()..].split_whitespace().collect();
    let safe = |word: &str| {
        !word.is_empty()
            && word.len() <= 32
            && word
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    };
    match words.as_slice() {
        [os, arch, hash] if safe(os) && safe(arch) => Some(Probe {
            os: os.to_string(),
            arch: arch.to_string(),
            hash: (hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()))
                .then(|| hash.to_ascii_lowercase()),
        }),
        _ => None,
    }
}

fn run_probe(
    target: &SshTarget,
    options: &SshOptions,
    script: &str,
    input: Option<&[u8]>,
) -> anyhow::Result<Probe> {
    let marker = format!("RHBOOT-{}", nonce());
    let script = script.replace("@MARKER@", &marker);
    let mut command = ssh_command(target, options, &in_sh(&script));
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().context("could not start ssh")?;
    if let Some(input) = input {
        let mut stdin = child.stdin.take().expect("piped");
        stdin
            .write_all(input)
            .context("could not upload the agent")?;
    }
    let output = child.wait_with_output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if let Some(probe) = parse_probe(&stdout, &marker) {
        return Ok(probe);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = stderr.trim();
    if detail.is_empty() {
        bail!("the server did not answer as expected: {}", stdout.trim());
    }
    bail!("{detail}");
}

/// Makes sure the agent of this app runs on the server and returns the
/// command that connects to it with `nonce`.
pub fn prepare_agent(
    target: &SshTarget,
    options: &SshOptions,
    version: &str,
    nonce: &str,
    progress: &dyn Fn(Stage),
) -> anyhow::Result<Command> {
    if !version
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || ".-+".contains(c))
    {
        bail!("unexpected version {version}");
    }
    progress(Stage::Checking);
    let probe = run_probe(target, options, &probe_script(version, "@MARKER@"), None)?;
    let rust_target = agent_target(&probe.os, &probe.arch)
        .with_context(|| format!("{} on {} is not supported yet", probe.os, probe.arch))?;
    let binary = find_agent(rust_target)
        .with_context(|| format!("this installation has no agent for {rust_target}"))?;
    let expected = sha256_file(&binary)?;
    if probe.hash.as_deref() != Some(expected.as_str()) {
        progress(Stage::Uploading);
        let bytes = std::fs::read(&binary)?;
        let dir = install_dir(version, &probe.os, &probe.arch);
        let upload = format!(
            "umask 077; d=\"{dir}\"; mkdir -p \"$d\" && [ -O \"$d\" ] && chmod 700 \"$d\" && \
             cat > \"$d/.upload\" && chmod 700 \"$d/.upload\" && mv -f \"$d/.upload\" \"$d/repohive-agent\" && {}",
            probe_script(version, "@MARKER@")
        );
        let after = run_probe(target, options, &upload, Some(&bytes))?;
        if after.hash.as_deref() != Some(expected.as_str()) {
            bail!("the uploaded agent does not match (SHA-256 differs)");
        }
    }
    progress(Stage::Starting);
    let agent = format!(
        "{}/repohive-agent",
        install_dir(version, &probe.os, &probe.arch)
    );
    let connect = format!("exec \"{agent}\" connect --nonce {nonce}");
    if !nonce.chars().all(|c| c.is_ascii_alphanumeric()) {
        bail!("bad nonce");
    }
    Ok(ssh_command(target, options, &in_sh(&connect)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_targets() {
        assert_eq!(
            SshTarget::parse("dev@box:2222").unwrap(),
            SshTarget {
                destination: "dev@box".into(),
                port: Some(2222)
            }
        );
        assert_eq!(SshTarget::parse(" build ").unwrap().destination, "build");
        assert_eq!(SshTarget::parse("[::1]").unwrap().destination, "::1");
        assert_eq!(SshTarget::parse("fe80::1").unwrap().port, None);
        for bad in [
            "",
            "-oProxyCommand=x",
            "a b",
            "host;rm",
            "a$(x)",
            "a'b",
            "a\nb",
        ] {
            assert!(SshTarget::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn ssh_options_keep_a_plain_pipe() {
        let target = SshTarget::parse("dev@box:22").unwrap();
        let command = ssh_command(&target, &SshOptions::default(), "true");
        let args: Vec<String> = command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        for expected in [
            "ForwardAgent=no",
            "RemoteCommand=none",
            "ClearAllForwardings=yes",
        ] {
            assert!(args.iter().any(|a| a == expected), "{expected}");
        }
        let dashes = args.iter().position(|a| a == "--").unwrap();
        assert_eq!(args[dashes + 1..], ["dev@box", "true"]);
        assert!(!args.iter().any(|a| a.contains("StrictHostKeyChecking")));
    }

    #[test]
    fn reads_hosts_from_ssh_config() {
        let config = "Host build gpu-box\n  HostName 10.0.0.5\nHost *.internal !x\nhost=lab\nMatch all\nHost build\n";
        assert_eq!(parse_config_hosts(config), ["build", "gpu-box", "lab"]);
    }

    #[test]
    fn probe_output_is_validated() {
        let marker = "RHBOOT-x";
        let hash = "a".repeat(64);
        let ok = format!("Welcome!\nRHBOOT-x Linux x86_64 {hash}\n");
        assert_eq!(
            parse_probe(&ok, marker),
            Some(Probe {
                os: "Linux".into(),
                arch: "x86_64".into(),
                hash: Some(hash.clone())
            })
        );
        assert_eq!(
            parse_probe("RHBOOT-x Linux x86_64 -", marker).unwrap().hash,
            None
        );
        assert!(parse_probe("RHBOOT-x Linux $(rm) -", marker).is_none());
        assert!(parse_probe("RHBOOT-x Linux", marker).is_none());
        assert!(parse_probe("nothing", marker).is_none());
        assert!(!probe_script("0.2.0", marker).contains('\''));
    }
}
