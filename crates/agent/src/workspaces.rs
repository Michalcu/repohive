//! Workspaces the agent serves: their session trees, the state of their
//! sessions (kept while no client is connected) and what clients ask about
//! them (git, transcripts).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use domain::tracker::{HookKind, SessionState, Tracker};
use domain::workspace::workspace_id;
use infrastructure::claude::{self, TranscriptIndex};
use infrastructure::git;
use infrastructure::overview::{self, OverviewRequest};
use infrastructure::pty::StartSpec;
use protocol::{
    Event, OverviewQuery, Request, Response, StartSession, TranscriptItem, WorkspaceInfo,
};

use crate::daemon::Daemon;
use crate::paths::write_private;

pub struct WorkspaceEntry {
    path: PathBuf,
    project_dir: PathBuf,
    dir: PathBuf,
    tracker: Tracker,
    clients: HashSet<u64>,
}

pub struct Shared {
    pub claude_config: PathBuf,
    pub transcripts: Arc<TranscriptIndex>,
    pub data_root: PathBuf,
}

impl WorkspaceEntry {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn has_client(&self, client: u64) -> bool {
        self.clients.contains(&client)
    }

    fn tree_file(&self) -> PathBuf {
        self.dir.join("sessions.json")
    }

    fn settings_file(&self, key: &str) -> PathBuf {
        self.dir.join("settings").join(format!("{key}.json"))
    }
}

/// Session keys become file names; they are UUIDs, nothing else is taken.
pub(crate) fn check_key(key: &str) -> anyhow::Result<()> {
    if key.is_empty()
        || key.len() > 64
        || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        bail!("invalid session key");
    }
    Ok(())
}

/// Single quotes for the shell that Claude Code runs hook commands with.
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

impl Daemon {
    /// Requests that may take a while; they are answered from a thread of
    /// their own so that typing on the same connection is not held up.
    pub fn is_slow(request: &Request) -> bool {
        matches!(
            request,
            Request::ListDir { .. }
                | Request::Overview(_)
                | Request::Diff { .. }
                | Request::Log { .. }
                | Request::Branches { .. }
                | Request::Transcripts { .. }
                | Request::Title { .. }
                | Request::Plan { .. }
        )
    }

    pub fn open_workspace(&self, client: u64, path: &str) -> anyhow::Result<Response> {
        let path = std::fs::canonicalize(path).with_context(|| format!("{path} does not exist"))?;
        if !path.is_dir() {
            bail!("{} is not a folder", path.display());
        }
        let path_text = path.to_string_lossy().into_owned();
        let id = workspace_id(&path_text);
        let shared = self.shared();
        let mut workspaces = self.workspaces.lock().expect("workspaces poisoned");
        let entry = workspaces
            .entry(id.clone())
            .or_insert_with(|| WorkspaceEntry {
                project_dir: claude::project_dir(&shared.claude_config, &path),
                dir: shared.data_root.join(&id),
                path: path.clone(),
                tracker: Tracker::default(),
                clients: HashSet::new(),
            });
        entry.clients.insert(client);
        let tree = std::fs::read_to_string(entry.tree_file()).unwrap_or_default();
        let sessions: Vec<(String, SessionState)> = entry
            .tracker
            .keys()
            .map(|key| (key.clone(), entry.tracker.state(key)))
            .collect();
        let terminals = self.terminals.lock().expect("terminals poisoned");
        let running = sessions
            .iter()
            .map(|(key, _)| key.clone())
            .filter(|key| terminals.get(key).is_some_and(|t| t.exit_code.is_none()))
            .collect();
        let mut shells: Vec<u32> = terminals
            .iter()
            .filter(|(_, entry)| entry.exit_code.is_none())
            .filter_map(|(key, _)| protocol::shell_of(&id, key))
            .collect();
        shells.sort_unstable();
        Ok(Response::Workspace(WorkspaceInfo {
            id,
            path: path_text,
            tree,
            sessions,
            running,
            shells,
        }))
    }

    pub fn save_tree(
        &self,
        client: u64,
        workspace: &str,
        tree: String,
    ) -> anyhow::Result<Response> {
        serde_json::from_str::<serde_json::Value>(&tree).context("the tree is not JSON")?;
        let file = {
            let workspaces = self.workspaces.lock().expect("workspaces poisoned");
            workspaces
                .get(workspace)
                .context("unknown workspace")?
                .tree_file()
        };
        write_private(&file, tree.as_bytes())?;
        self.broadcast(
            workspace,
            Some(client),
            Event::Tree {
                workspace: workspace.to_owned(),
                tree,
            },
        );
        Ok(Response::Done)
    }

    pub fn start_session(self: &Arc<Self>, start: StartSession) -> anyhow::Result<Response> {
        check_key(&start.key)?;
        check_key(&start.claude_id)?;
        let executable = std::env::current_exe().context("the agent's own path is unknown")?;
        let executable = quote(&executable.to_string_lossy());
        let (dir, settings_file, project_dir) = {
            let workspaces = self.workspaces.lock().expect("workspaces poisoned");
            let entry = workspaces
                .get(&start.workspace)
                .context("unknown workspace")?;
            (
                entry.path.clone(),
                entry.settings_file(&start.key),
                entry.project_dir.clone(),
            )
        };
        let hook = format!("{executable} hook {} {}", start.workspace, start.key);
        let status = format!("{executable} statusline {} {}", start.workspace, start.key);
        let settings = claude::command_session_settings(&hook, &status);
        write_private(&settings_file, &serde_json::to_vec_pretty(&settings)?)?;

        let mut args = if claude::transcript_exists(&project_dir, &start.claude_id) {
            vec!["--resume".to_owned(), start.claude_id.clone()]
        } else {
            vec!["--session-id".to_owned(), start.claude_id.clone()]
        };
        args.push("--settings".to_owned());
        args.push(settings_file.to_string_lossy().into_owned());
        args.extend(start.extra_args.iter().map(|arg| arg.trim().to_owned()));
        let spec = StartSpec {
            command: start.command,
            args,
            env: vec![("CLAUDE_CODE_SCROLL_SPEED".to_owned(), "1".to_owned())],
            dir,
            shell: false,
            cols: start.cols,
            rows: start.rows,
        };
        self.start(&start.key, spec)?;
        let state = {
            let mut workspaces = self.workspaces.lock().expect("workspaces poisoned");
            let entry = workspaces
                .get_mut(&start.workspace)
                .context("unknown workspace")?;
            entry.tracker.started(&start.key, SystemTime::now());
            entry.tracker.state(&start.key)
        };
        self.broadcast_state(&start.workspace, &start.key, state);
        Ok(Response::Done)
    }

    /// One of the workspace's shells: the user's login shell in its folder.
    pub fn start_shell(
        self: &Arc<Self>,
        workspace: &str,
        shell: u32,
        cols: u16,
        rows: u16,
    ) -> anyhow::Result<Response> {
        let dir = {
            let workspaces = self.workspaces.lock().expect("workspaces poisoned");
            workspaces
                .get(workspace)
                .context("unknown workspace")?
                .path
                .clone()
        };
        let spec = StartSpec {
            command: String::new(),
            args: Vec::new(),
            env: Vec::new(),
            dir,
            shell: true,
            cols,
            rows,
        };
        self.start(&protocol::shell_key(workspace, shell), spec)?;
        Ok(Response::Done)
    }

    pub fn seen(&self, workspace: &str, key: &str) -> anyhow::Result<Response> {
        let state = {
            let mut workspaces = self.workspaces.lock().expect("workspaces poisoned");
            let entry = workspaces.get_mut(workspace).context("unknown workspace")?;
            entry
                .tracker
                .seen(key, SystemTime::now())
                .then(|| entry.tracker.state(key))
        };
        if let Some(state) = state {
            self.broadcast_state(workspace, key, state);
        }
        Ok(Response::Done)
    }

    pub fn remove_session(&self, workspace: &str, key: &str) -> anyhow::Result<Response> {
        check_key(key)?;
        if let Some(entry) = self.terminals.lock().expect("terminals poisoned").get(key) {
            entry.terminal.kill();
        }
        let mut workspaces = self.workspaces.lock().expect("workspaces poisoned");
        let entry = workspaces.get_mut(workspace).context("unknown workspace")?;
        entry.tracker.forget(key);
        let _ = std::fs::remove_file(entry.settings_file(key));
        Ok(Response::Done)
    }

    pub fn hook(&self, workspace: &str, key: &str, payload: &str) -> anyhow::Result<Response> {
        let event = claude::parse_hook(key, payload.as_bytes()).context("not a hook call")?;
        let (state, path) = {
            let mut workspaces = self.workspaces.lock().expect("workspaces poisoned");
            let entry = workspaces.get_mut(workspace).context("unknown workspace")?;
            let path = entry.path.clone();
            let state = HookKind::of(&event.event_name, &event.notification_type)
                .and_then(|kind| entry.tracker.hook(key, kind, SystemTime::now()))
                .map(|(_, after)| after);
            (state, path)
        };
        if let Some(state) = state {
            self.broadcast_state(workspace, key, state);
        }
        // Files pasted into the session stay if the prompt carries them.
        if event.event_name == "UserPromptSubmit" && event.agent_id.is_empty() {
            infrastructure::pastes::prompt_sent(&path, key, &event.prompt);
        }
        self.broadcast(
            workspace,
            None,
            Event::Hook {
                workspace: workspace.to_owned(),
                key: key.to_owned(),
                event_name: event.event_name,
                session_id: event.session_id,
                agent_id: event.agent_id,
                tool_name: event.tool_name,
            },
        );
        self.touch();
        Ok(Response::Done)
    }

    pub fn status_line(
        &self,
        workspace: &str,
        key: &str,
        payload: &str,
    ) -> anyhow::Result<Response> {
        let report = claude::parse_status(key, payload.as_bytes()).context("not a status line")?;
        let state = {
            let mut workspaces = self.workspaces.lock().expect("workspaces poisoned");
            let entry = workspaces.get_mut(workspace).context("unknown workspace")?;
            entry
                .tracker
                .info(key, report.info())
                .then(|| entry.tracker.state(key))
        };
        if let Some(state) = state {
            self.broadcast_state(workspace, key, state);
        }
        Ok(Response::Done)
    }

    /// A terminal ended: the session of whichever workspace has it.
    pub fn session_exited(&self, key: &str, code: i32) {
        let found = {
            let mut workspaces = self.workspaces.lock().expect("workspaces poisoned");
            workspaces.iter_mut().find_map(|(id, entry)| {
                if !entry.tracker.keys().any(|k| k == key) {
                    return None;
                }
                entry.tracker.exited(key, code, SystemTime::now());
                Some((id.clone(), entry.tracker.state(key)))
            })
        };
        if let Some((workspace, state)) = found {
            self.broadcast_state(&workspace, key, state);
        }
    }

    /// Pasted files the sessions did not send, and old ones, go (once a
    /// minute).
    pub fn forget_pastes(&self) {
        let paths: Vec<PathBuf> = self
            .workspaces
            .lock()
            .expect("workspaces poisoned")
            .values()
            .map(|entry| entry.path.clone())
            .collect();
        for path in paths {
            infrastructure::pastes::forget_old(&path);
        }
    }

    pub fn client_gone(&self, client: u64) {
        for entry in self
            .workspaces
            .lock()
            .expect("workspaces poisoned")
            .values_mut()
        {
            entry.clients.remove(&client);
        }
    }

    fn broadcast_state(&self, workspace: &str, key: &str, state: SessionState) {
        self.broadcast(
            workspace,
            None,
            Event::Session {
                workspace: workspace.to_owned(),
                key: key.to_owned(),
                state,
            },
        );
    }

    /// Sends an event to the clients that opened a workspace.
    fn broadcast(&self, workspace: &str, except: Option<u64>, event: Event) {
        let clients: Vec<u64> = self
            .workspaces
            .lock()
            .expect("workspaces poisoned")
            .get(workspace)
            .map(|entry| {
                entry
                    .clients
                    .iter()
                    .copied()
                    .filter(|c| Some(*c) != except)
                    .collect()
            })
            .unwrap_or_default();
        self.send_event(&clients, event);
    }

    /// The slow requests; called on a thread of their own.
    pub fn answer_slow(&self, request: Request) -> anyhow::Result<Response> {
        let json = |value: serde_json::Result<serde_json::Value>| -> anyhow::Result<Response> {
            Ok(Response::Json { value: value? })
        };
        match request {
            Request::ListDir { path } => Ok(Response::Dir(crate::host::list_dir(&path)?)),
            Request::Overview(query) => {
                let request = self.overview_request(query)?;
                let transcripts = self.shared().transcripts.clone();
                let result =
                    overview::compute(request, &transcripts).map_err(anyhow::Error::msg)?;
                json(serde_json::to_value(result))
            }
            Request::Diff {
                repo,
                change,
                has_head,
            } => {
                let repo = self.repository(&repo)?;
                json(serde_json::to_value(git::diff(&repo, &change, has_head)?))
            }
            Request::Log {
                repo,
                branch,
                has_upstream,
            } => {
                let repo = self.repository(&repo)?;
                json(serde_json::to_value(git::log_of(
                    &repo,
                    branch.as_deref(),
                    has_upstream,
                )?))
            }
            Request::Branches { repo } => {
                let repo = self.repository(&repo)?;
                json(serde_json::to_value(git::branches(&repo)?))
            }
            Request::Transcripts { workspace } => {
                let project_dir = self.project_dir(&workspace)?;
                let items = self
                    .shared()
                    .transcripts
                    .list(&project_dir)?
                    .into_iter()
                    .map(|summary| TranscriptItem {
                        modified: summary
                            .modified
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_millis() as i64)
                            .unwrap_or(0),
                        id: summary.id,
                        title: summary.title,
                        first_message: summary.first_message,
                    })
                    .collect();
                Ok(Response::Transcripts { items })
            }
            Request::Title {
                workspace,
                claude_id,
            } => {
                let project_dir = self.project_dir(&workspace)?;
                let title = self.shared().transcripts.title(&project_dir, &claude_id);
                Ok(Response::Title { title })
            }
            Request::Plan {
                workspace,
                claude_id,
            } => {
                let project_dir = self.project_dir(&workspace)?;
                let shared = self.shared();
                let plan = shared
                    .transcripts
                    .plan(&shared.claude_config, &project_dir, &claude_id);
                let (path, text) = plan.map(|plan| (plan.path, plan.text)).unwrap_or_default();
                Ok(Response::Plan { path, text })
            }
            _ => bail!("not a slow request"),
        }
    }

    fn overview_request(&self, query: OverviewQuery) -> anyhow::Result<OverviewRequest> {
        let workspaces = self.workspaces.lock().expect("workspaces poisoned");
        let entry = workspaces
            .get(&query.workspace)
            .context("unknown workspace")?;
        Ok(OverviewRequest {
            root: entry.path.clone(),
            project_dir: entry.project_dir.clone(),
            depth: query.depth.clamp(1, 12),
            skip_dirs: query.skip_dirs,
            show_ignored: query.show_ignored,
            ignored_excludes: query.ignored_excludes,
            sessions: query.sessions,
            work_log: entry.tracker.work_log().clone(),
        })
    }

    fn project_dir(&self, workspace: &str) -> anyhow::Result<PathBuf> {
        let workspaces = self.workspaces.lock().expect("workspaces poisoned");
        Ok(workspaces
            .get(workspace)
            .context("unknown workspace")?
            .project_dir
            .clone())
    }

    /// A repository inside one of the open workspaces; git runs nowhere else.
    fn repository(&self, repo: &str) -> anyhow::Result<PathBuf> {
        let path = std::fs::canonicalize(repo).with_context(|| format!("{repo} does not exist"))?;
        let workspaces = self.workspaces.lock().expect("workspaces poisoned");
        if !workspaces
            .values()
            .any(|entry| path.starts_with(&entry.path))
        {
            bail!("{} is not in an open workspace", path.display());
        }
        Ok(path)
    }
}

/// The Claude Code configuration folder as the user's login shell sets it
/// (the agent may have been started from a shell without the profile).
pub fn claude_config_dir() -> PathBuf {
    let from_shell = std::env::var("SHELL")
        .ok()
        .filter(|shell| Path::new(shell).is_absolute())
        .and_then(|shell| {
            std::process::Command::new(shell)
                .args(["-l", "-c", "printf %s \"$CLAUDE_CONFIG_DIR\""])
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .output()
                .ok()
        })
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|dir| dir.starts_with('/'));
    match from_shell {
        Some(dir) => PathBuf::from(dir),
        None => claude::config_dir(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_checked_before_they_become_file_names() {
        assert!(check_key("0b6c4a1e-9f3d-4e2a-8c7b-1d2e3f4a5b6c").is_ok());
        for bad in ["", "../x", "a/b", "a b", "a'b", &"x".repeat(65)] {
            assert!(check_key(bad).is_err(), "{bad:?}");
        }
        assert_eq!(quote("/home/o'neil/a"), "'/home/o'\\''neil/a'");
    }
}
