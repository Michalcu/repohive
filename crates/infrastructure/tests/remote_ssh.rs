//! Remote workspaces end to end over real SSH: installing the agent,
//! connecting, mirroring a terminal and reattaching after a disconnect.
//!
//! Needs a test server and an agent built for it, so it runs only when
//! `REPOHIVE_SSH_TEST` names a host, with `REPOHIVE_SSH_TEST_CONFIG` as the
//! ssh configuration file and `REPOHIVE_AGENT_DIR` pointing at the agents
//! (for example the cargo target folder).
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use infrastructure::remote::client::{ConnectionEvent, RemoteClient};
use infrastructure::remote::ssh::{self, SshOptions, SshTarget, Stage};
use infrastructure::terminal::alacritty_terminal::grid::Dimensions;
use infrastructure::terminal::alacritty_terminal::index::{Column, Line};
use infrastructure::terminal::{GridSize, Terminal, TerminalListener};
use protocol::{Request, Response, shell_key};

struct Quiet;
impl TerminalListener for Quiet {
    fn output(&self, _key: &str) {}
    fn exited(&self, _key: &str, _code: i32) {}
}

fn screen_text(terminal: &Terminal) -> String {
    let screen = terminal.screen().lock().unwrap();
    let grid = screen.grid();
    (0..grid.screen_lines() as i32)
        .map(|line| {
            let row = &grid[Line(line)];
            (0..grid.columns())
                .map(|c| row[Column(c)].c)
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn wait_for(terminal: &Terminal, text: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !screen_text(terminal).contains(text) {
        assert!(
            Instant::now() < deadline,
            "no {text:?} in:\n{}",
            screen_text(terminal)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn connect(
    target: &SshTarget,
    options: &SshOptions,
    stages: &Mutex<Vec<Stage>>,
) -> Arc<RemoteClient> {
    let nonce = ssh::nonce();
    let command = ssh::prepare_agent(
        target,
        options,
        env!("CARGO_PKG_VERSION"),
        &nonce,
        &|stage| stages.lock().unwrap().push(stage),
    )
    .expect("the agent is ready");
    RemoteClient::spawn(command, &nonce, Box::new(|_event: ConnectionEvent| {})).expect("connected")
}

#[test]
fn installs_connects_and_reattaches() {
    let Ok(host) = std::env::var("REPOHIVE_SSH_TEST") else {
        eprintln!("REPOHIVE_SSH_TEST is not set; skipped");
        return;
    };
    let control = std::env::temp_dir().join(format!("rh-ssh-control-{}", std::process::id()));
    std::fs::create_dir_all(&control).unwrap();
    std::fs::set_permissions(&control, std::fs::Permissions::from_mode(0o700)).unwrap();
    let options = SshOptions {
        askpass: None,
        control_dir: Some(control.clone()),
        config_file: std::env::var_os("REPOHIVE_SSH_TEST_CONFIG").map(Into::into),
    };
    let target = SshTarget::parse(&host).unwrap();

    // A clean server: no agent installed, none running (a Windows server
    // does not run sh).
    let clean = ssh::ssh_command(
        &target,
        &options,
        "sh -c 'pkill -f \"[r]epohive-agent daemon\"; rm -rf \"$HOME/.local/share/repohive-agent\"; true'",
    )
    .output()
    .unwrap();
    if !clean.status.success() {
        let script = "Get-Process repohive-agent -ErrorAction SilentlyContinue | Stop-Process -Force\n\
                      Start-Sleep -Seconds 1\n\
                      Get-ChildItem (Join-Path $env:LOCALAPPDATA 'repohive-agent') -Directory -Filter '*-Windows-*' -ErrorAction SilentlyContinue | Remove-Item -Recurse -Force";
        let clean = ssh::ssh_command(&target, &options, &ssh::powershell_command(script))
            .status()
            .unwrap();
        assert!(clean.success());
    }

    let stages = Mutex::new(Vec::new());
    let client = connect(&target, &options, &stages);
    assert_eq!(
        *stages.lock().unwrap(),
        [Stage::Checking, Stage::Uploading, Stage::Starting]
    );
    let Ok(Response::Hello(info)) = client.call(Request::Hello, Duration::from_secs(10)) else {
        panic!("no hello");
    };
    assert!(!info.home.is_empty());

    let open = Request::OpenWorkspace {
        path: info.home.clone(),
    };
    let Ok(Response::Workspace(workspace)) = client.call(open, Duration::from_secs(10)) else {
        panic!("not opened");
    };
    let key = shell_key(&workspace.id, 1);
    let start = Request::StartShell {
        workspace: workspace.id.clone(),
        shell: 1,
        cols: 50,
        rows: 10,
    };
    assert_eq!(
        client.call(start, Duration::from_secs(10)),
        Ok(Response::Done)
    );
    let size = GridSize { cols: 50, rows: 10 };
    let terminal = client
        .attach(&key, size, Arc::new(Quiet), Duration::from_secs(10))
        .unwrap();
    // PowerShell's prompt ends in ">"; it takes `$((…))` too.
    wait_for(&terminal, if info.os == "windows" { ">" } else { "$" });
    terminal.write(b"echo ok-$((1+1))\r").unwrap();
    wait_for(&terminal, "ok-2");
    client.close();
    drop(client);

    // The second connection finds the agent installed and the terminal
    // still running.
    let stages = Mutex::new(Vec::new());
    let client = connect(&target, &options, &stages);
    assert_eq!(*stages.lock().unwrap(), [Stage::Checking, Stage::Starting]);
    let terminal = client
        .attach(&key, size, Arc::new(Quiet), Duration::from_secs(10))
        .unwrap();
    wait_for(&terminal, "ok-2");
    terminal.kill();
    let _ = client.call(Request::Shutdown, Duration::from_secs(10));
    client.close();
    let _ = std::fs::remove_dir_all(&control);
}
