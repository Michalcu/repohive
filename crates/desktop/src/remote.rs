//! Connections to agents on other computers. There is one connection per
//! host, shared by the windows of its workspaces; when it drops, the windows
//! keep their last screens and the app reconnects with growing pauses.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use domain::workspace::workspace_id;
use infrastructure::remote::client::{ConnectionEvent, RemoteClient};
use infrastructure::remote::ssh::{self, SshOptions, SshTarget, Stage};
use infrastructure::store::KnownWorkspace;
use protocol::{Event, Request, Response, WorkspaceInfo};
use slint::ComponentHandle;

use crate::app::{App, post};
use crate::workspace::Workspace;

type Then = Box<dyn FnOnce(&Rc<App>, Result<Arc<RemoteClient>, String>)>;

/// State of the connections; part of `App`.
#[derive(Default)]
pub struct Remotes {
    clients: HashMap<String, Arc<RemoteClient>>,
    /// Callbacks waiting for a connection that is being made.
    waiting: HashMap<String, Vec<Then>>,
    /// Failed reconnection attempts per host, and the timer of the next one.
    retries: HashMap<String, (u32, slint::Timer)>,
}

/// `ssh://host/path` as known workspaces store remote folders; a Windows
/// path follows the slash: `ssh://host/C:\\dev\\ws`.
pub fn remote_uri(host: &str, path: &str) -> String {
    if path.starts_with('/') {
        format!("ssh://{host}{path}")
    } else {
        format!("ssh://{host}/{path}")
    }
}

/// The host and path of `ssh://host/path`.
pub fn parse_remote_uri(uri: &str) -> Option<(String, String)> {
    let rest = uri.strip_prefix("ssh://")?;
    let slash = rest.find('/')?;
    let (host, path) = rest.split_at(slash);
    let path = match path.strip_prefix('/') {
        Some(windows) if domain::workspace::is_windows_path(windows) => windows,
        _ => path,
    };
    (!host.is_empty()).then(|| (host.to_owned(), path.to_owned()))
}

fn ssh_options() -> SshOptions {
    let control_dir = directories::BaseDirs::new()
        .and_then(|dirs| dirs.runtime_dir().map(|dir| dir.join("repohive-ssh")))
        .or_else(|| {
            directories::ProjectDirs::from("", "", "repohive").map(|d| d.config_dir().join("ssh"))
        });
    if let Some(dir) = &control_dir {
        let _ = std::fs::create_dir_all(dir);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
    }
    SshOptions {
        askpass: std::env::current_exe().ok(),
        control_dir,
        config_file: std::env::var_os("REPOHIVE_SSH_CONFIG").map(PathBuf::from),
    }
}

impl App {
    /// The windows of workspaces on `host`.
    fn remote_windows(&self, host: &str) -> Vec<Rc<Workspace>> {
        self.workspaces
            .borrow()
            .values()
            .filter(|ws| ws.remote().is_some_and(|remote| remote.host == host))
            .cloned()
            .collect()
    }

    /// Opens a folder on another computer in its own window.
    pub fn open_remote(self: &Rc<Self>, host: &str, path: &str) {
        let target = match SshTarget::parse(host) {
            Ok(target) => target,
            Err(error) => {
                self.home_error("remote-failed", &error.to_string());
                return;
            }
        };
        let host = target.label();
        let path = path.to_owned();
        self.connect(
            host.clone(),
            Box::new(move |app, result| match result {
                Ok(client) => app.request_workspace(&host, client, path),
                Err(error) => app.home_error("remote-failed", &error),
            }),
        );
    }

    fn request_workspace(self: &Rc<Self>, host: &str, client: Arc<RemoteClient>, path: String) {
        let host = host.to_owned();
        let for_answer = client.clone();
        client.request(Request::OpenWorkspace { path }, move |result| {
            post(move |app| match result {
                Ok(Response::Workspace(info)) => {
                    app.remote_workspace_opened(host, for_answer, info)
                }
                Ok(other) => app.home_error("remote-failed", &format!("{other:?}")),
                Err(error) => app.home_error("open-failed", &error),
            });
        });
    }

    fn remote_workspace_opened(
        self: &Rc<Self>,
        host: String,
        client: Arc<RemoteClient>,
        info: WorkspaceInfo,
    ) {
        self.set_home_status("");
        let uri = remote_uri(&host, &info.path);
        let id = workspace_id(&uri);
        if let Some(existing) = self.workspaces.borrow().get(&id).cloned() {
            existing.reconnected(client, info);
            existing.bring_forward();
            self.hide_home();
            return;
        }
        {
            let mut config = self.config.borrow_mut();
            let now = chrono::Utc::now().timestamp_millis();
            match config.workspaces.iter_mut().find(|known| known.path == uri) {
                Some(known) => known.last_opened_ms = now,
                None => config.workspaces.push(KnownWorkspace {
                    path: uri.clone(),
                    color: None,
                    last_opened_ms: now,
                    window: None,
                }),
            }
        }
        self.save_config();
        let agent_version = client.handshake.agent_version.clone();
        let link = Arc::new(Mutex::new(Some(client)));
        let workspace = match Workspace::open_remote(self, id.clone(), host, link, info) {
            Ok(workspace) => workspace,
            Err(error) => {
                self.home_error("open-failed", &error.to_string());
                return;
            }
        };
        // Sessions of an older agent keep running; it is updated when it is
        // restarted, which ends them, so the user decides when.
        if agent_version != env!("CARGO_PKG_VERSION") {
            workspace.show_error("agent-version", &agent_version);
        }
        self.apply_language();
        workspace.refresh_sessions();
        crate::updates_ui::show_state(self, workspace.window());
        self.workspaces.borrow_mut().insert(id, workspace.clone());
        workspace.show();
        workspace.request_refresh();
        self.hide_home();
        self.refresh_home();
    }

    /// Makes sure a connection to `host` exists, then calls `then` on the UI
    /// thread. The agent is installed or updated on the way.
    fn connect(self: &Rc<Self>, host: String, then: Then) {
        let live = self
            .remotes
            .borrow()
            .clients
            .get(&host)
            .filter(|client| client.is_open())
            .cloned();
        if let Some(client) = live {
            then(self, Ok(client));
            return;
        }
        let already = {
            let mut remotes = self.remotes.borrow_mut();
            let waiting = remotes.waiting.entry(host.clone()).or_default();
            waiting.push(then);
            waiting.len() > 1
        };
        if already {
            return;
        }
        self.set_home_status(&format!("connect:{host}"));
        let options = ssh_options();
        std::thread::spawn(move || {
            let result = (|| -> anyhow::Result<Arc<RemoteClient>> {
                let target = SshTarget::parse(&host)?;
                let nonce = ssh::nonce();
                let progress_host = host.clone();
                let command = ssh::prepare_agent(
                    &target,
                    &options,
                    env!("CARGO_PKG_VERSION"),
                    &nonce,
                    &move |stage| {
                        let code = match stage {
                            Stage::Checking => "connect",
                            Stage::Uploading => "upload",
                            Stage::Starting => "start",
                        };
                        let status = format!("{code}:{progress_host}");
                        post(move |app| app.set_home_status(&status));
                    },
                )?;
                let event_host = host.clone();
                RemoteClient::spawn(
                    command,
                    &nonce,
                    Box::new(move |event| {
                        let host = event_host.clone();
                        post(move |app| app.on_remote_event(&host, event));
                    }),
                )
            })()
            .map_err(|error| format!("{error:#}"));
            post(move |app| app.connected(host, result));
        });
    }

    fn connected(self: &Rc<Self>, host: String, result: Result<Arc<RemoteClient>, String>) {
        self.set_home_status("");
        if let Ok(client) = &result {
            self.remotes
                .borrow_mut()
                .clients
                .insert(host.clone(), client.clone());
        }
        let waiting = self
            .remotes
            .borrow_mut()
            .waiting
            .remove(&host)
            .unwrap_or_default();
        for then in waiting {
            then(self, result.clone());
        }
    }

    fn on_remote_event(self: &Rc<Self>, host: &str, event: ConnectionEvent) {
        match event {
            ConnectionEvent::Agent(event) => {
                // Exits carry only the terminal's key: every window of the
                // host looks whether the terminal is one of its own.
                let target = match &event {
                    Event::Session { workspace, .. }
                    | Event::Tree { workspace, .. }
                    | Event::Hook { workspace, .. } => Some(workspace.clone()),
                    Event::Exited { .. } => None,
                };
                for window in self.remote_windows(host) {
                    let wanted = match &target {
                        Some(target) => window
                            .remote()
                            .is_some_and(|remote| &remote.agent_id == target),
                        None => true,
                    };
                    if wanted {
                        window.on_agent_event(event.clone());
                    }
                }
                self.refresh_home();
                self.update_badge();
            }
            ConnectionEvent::Closed(reason) => {
                self.remotes.borrow_mut().clients.remove(host);
                let windows = self.remote_windows(host);
                let Some(reason) = reason else { return };
                for window in &windows {
                    window.connection_lost(&reason);
                }
                if !windows.is_empty() {
                    self.schedule_reconnect(host.to_owned());
                }
            }
        }
    }

    /// Ends the agent on `host` with every session it runs; the windows of
    /// its workspaces close.
    pub fn stop_agent(self: &Rc<Self>, host: String) {
        let Some(client) = self.remotes.borrow().clients.get(&host).cloned() else {
            return;
        };
        let closing = client.clone();
        client.request(Request::Shutdown, move |_| {
            closing.close();
            post(move |app| app.close_remote_windows(&host));
        });
    }

    fn close_remote_windows(self: &Rc<Self>, host: &str) {
        {
            let mut remotes = self.remotes.borrow_mut();
            remotes.clients.remove(host);
            remotes.retries.remove(host);
        }
        // The home window first: closing the last window ends the app.
        self.show_home();
        for window in self.remote_windows(host) {
            let id = window.id.clone();
            let _ = window.window().hide();
            window.kill_all();
            self.workspace_closed(&id);
        }
    }

    /// Tries again after 2, 4, 8 … up to 60 seconds.
    fn schedule_reconnect(self: &Rc<Self>, host: String) {
        let attempts = self
            .remotes
            .borrow()
            .retries
            .get(&host)
            .map(|(attempts, _)| *attempts)
            .unwrap_or(0);
        let delay = Duration::from_secs((2u64 << attempts.min(5)).min(60));
        let timer = slint::Timer::default();
        let weak = Rc::downgrade(self);
        let timer_host = host.clone();
        timer.start(slint::TimerMode::SingleShot, delay, move || {
            if let Some(app) = weak.upgrade() {
                app.reconnect(timer_host.clone());
            }
        });
        self.remotes
            .borrow_mut()
            .retries
            .insert(host, (attempts + 1, timer));
    }

    fn reconnect(self: &Rc<Self>, host: String) {
        if self.remote_windows(&host).is_empty() {
            self.remotes.borrow_mut().retries.remove(&host);
            return;
        }
        let retry_host = host.clone();
        self.connect(
            host,
            Box::new(move |app, result| match result {
                Ok(client) => {
                    app.remotes.borrow_mut().retries.remove(&retry_host);
                    for window in app.remote_windows(&retry_host) {
                        let path = window.path().to_string_lossy().into_owned();
                        app.request_workspace(&retry_host, client.clone(), path);
                    }
                }
                Err(error) => {
                    for window in app.remote_windows(&retry_host) {
                        window.connection_lost(&error);
                    }
                    app.schedule_reconnect(retry_host);
                }
            }),
        );
    }
}

/// The connect dialog of the home window: choose a host, then a folder.
impl App {
    fn with_home(&self, change: impl FnOnce(&crate::HomeWindow)) {
        if let Some(home) = self.home.borrow().as_ref() {
            change(home);
        }
    }

    pub fn browse_start(&self) {
        let hosts: Vec<slint::SharedString> =
            ssh::config_hosts().into_iter().map(Into::into).collect();
        self.with_home(|home| {
            home.set_remote_hosts(slint::ModelRc::new(slint::VecModel::from(hosts)));
            home.set_remote_connected(false);
            home.set_remote_busy(false);
            home.set_remote_error(slint::SharedString::new());
            home.set_remote_visible(true);
        });
    }

    pub fn browse_connect(self: &Rc<Self>, host: String) {
        let label = match SshTarget::parse(&host) {
            Ok(target) => target.label(),
            Err(error) => {
                let text = error.to_string();
                self.with_home(|home| home.set_remote_error(text.into()));
                return;
            }
        };
        self.with_home(|home| {
            home.set_remote_busy(true);
            home.set_remote_error(slint::SharedString::new());
        });
        self.connect(
            label,
            Box::new(|app, result| match result {
                Ok(_) => {
                    app.with_home(|home| home.set_remote_connected(true));
                    app.browse_list(String::new());
                }
                Err(error) => app.with_home(|home| {
                    home.set_remote_busy(false);
                    home.set_remote_error(error.into());
                }),
            }),
        );
    }

    pub fn browse_list(self: &Rc<Self>, path: String) {
        let host = self
            .home
            .borrow()
            .as_ref()
            .map(|home| home.get_remote_host().to_string())
            .unwrap_or_default();
        let label = SshTarget::parse(&host).map(|t| t.label()).unwrap_or(host);
        let Some(client) = self.remotes.borrow().clients.get(&label).cloned() else {
            self.with_home(|home| home.set_remote_connected(false));
            return;
        };
        self.with_home(|home| home.set_remote_busy(true));
        client.request(Request::ListDir { path }, move |result| {
            post(move |app| {
                app.with_home(|home| {
                    home.set_remote_busy(false);
                    match result {
                        Ok(Response::Dir(listing)) => {
                            let dirs: Vec<crate::RemoteDir> = listing
                                .entries
                                .into_iter()
                                .map(|entry| crate::RemoteDir {
                                    name: entry.name.into(),
                                    repository: entry.repository,
                                })
                                .collect();
                            home.set_remote_dirs(slint::ModelRc::new(slint::VecModel::from(dirs)));
                            home.set_remote_parent(listing.parent.unwrap_or_default().into());
                            home.set_remote_path(listing.path.into());
                            home.set_remote_error(slint::SharedString::new());
                        }
                        Ok(other) => home.set_remote_error(format!("{other:?}").into()),
                        Err(error) => home.set_remote_error(error.into()),
                    }
                });
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_uris_round_trip() {
        let uri = remote_uri("dev@box:2222", "/srv/work space");
        assert_eq!(uri, "ssh://dev@box:2222/srv/work space");
        assert_eq!(
            parse_remote_uri(&uri),
            Some(("dev@box:2222".into(), "/srv/work space".into()))
        );
        assert_eq!(parse_remote_uri("/home/me/work"), None);
        assert_eq!(parse_remote_uri("ssh:///path"), None);
        let windows = remote_uri("win-box", r"C:\Users\Jan Novák\ws");
        assert_eq!(windows, r"ssh://win-box/C:\Users\Jan Novák\ws");
        assert_eq!(
            parse_remote_uri(&windows),
            Some(("win-box".into(), r"C:\Users\Jan Novák\ws".into()))
        );
        let share = remote_uri("win-box", r"\\server\share\ws");
        assert_eq!(
            parse_remote_uri(&share),
            Some(("win-box".into(), r"\\server\share\ws".into()))
        );
        assert_eq!(parse_remote_uri("ssh://host"), None);
    }
}
