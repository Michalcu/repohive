//! Where a workspace is: on this computer, or on another one where
//! `repohive-agent` runs. The window asks the same questions either way;
//! answers arrive on another thread and are passed on with `app::post`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use domain::git::FileChange;
use infrastructure::claude::{self, Plan, TranscriptIndex, TranscriptSummary};
use infrastructure::git::{self, Branches, CommitLog, DiffResult};
use infrastructure::overview::{self, Overview, OverviewRequest};
use infrastructure::remote::client::RemoteClient;
use protocol::{OverviewQuery, Request, Response};
use serde::de::DeserializeOwned;

pub type Done<T> = Box<dyn FnOnce(Result<T, String>) + Send>;

/// The connection of a remote workspace; empty while it is down, replaced
/// when it comes back.
pub type Link = Arc<Mutex<Option<Arc<RemoteClient>>>>;

/// A workspace on another computer as the window knows it.
pub struct RemoteWorkspace {
    /// What the user connected to (`host` or `user@host:port`).
    pub host: String,
    /// The workspace's ID at the agent.
    pub agent_id: String,
    pub link: Link,
}

fn client_of(link: &Link) -> Option<Arc<RemoteClient>> {
    link.lock().expect("link poisoned").clone()
}

fn send(
    link: &Link,
    request: Request,
    done: impl FnOnce(Result<Response, String>) + Send + 'static,
) {
    match client_of(link) {
        Some(client) => client.request(request, done),
        None => done(Err("not connected".to_owned())),
    }
}

impl RemoteWorkspace {
    pub fn client(&self) -> Option<Arc<RemoteClient>> {
        client_of(&self.link)
    }

    /// Sends a request, or answers it with an error while disconnected.
    pub fn request(
        &self,
        request: Request,
        done: impl FnOnce(Result<Response, String>) + Send + 'static,
    ) {
        send(&self.link, request, done);
    }
}

pub enum Host {
    Local {
        transcripts: Arc<TranscriptIndex>,
        project_dir: PathBuf,
    },
    Remote(RemoteWorkspace),
}

fn json<T: DeserializeOwned>(result: Result<Response, String>) -> Result<T, String> {
    match result? {
        Response::Json { value } => serde_json::from_value(value).map_err(|e| e.to_string()),
        other => Err(format!("unexpected answer {other:?}")),
    }
}

fn spawn(work: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name("work".into()).spawn(work);
}

impl Host {
    pub fn remote(&self) -> Option<&RemoteWorkspace> {
        match self {
            Host::Remote(remote) => Some(remote),
            Host::Local { .. } => None,
        }
    }

    pub fn overview(&self, request: OverviewRequest, done: Done<Overview>) {
        match self {
            Host::Local { transcripts, .. } => {
                let transcripts = transcripts.clone();
                spawn(move || done(overview::compute(request, &transcripts)));
            }
            Host::Remote(remote) => {
                let query = OverviewQuery {
                    workspace: remote.agent_id.clone(),
                    depth: request.depth,
                    skip_dirs: request.skip_dirs,
                    show_ignored: request.show_ignored,
                    ignored_excludes: request.ignored_excludes,
                    sessions: request.sessions,
                };
                remote.request(Request::Overview(query), move |result| done(json(result)));
            }
        }
    }

    pub fn diff(&self, repo: PathBuf, change: FileChange, has_head: bool, done: Done<DiffResult>) {
        match self {
            Host::Local { .. } => {
                spawn(move || done(git::diff(&repo, &change, has_head).map_err(|e| e.to_string())))
            }
            Host::Remote(remote) => {
                let request = Request::Diff {
                    repo: repo.to_string_lossy().into_owned(),
                    change,
                    has_head,
                };
                remote.request(request, move |result| done(json(result)));
            }
        }
    }

    /// The branches of a repository and the history of one of them.
    pub fn commits(
        &self,
        repo: PathBuf,
        branch: Option<String>,
        has_upstream: bool,
        done: Done<(Branches, CommitLog)>,
    ) {
        match self {
            Host::Local { .. } => spawn(move || {
                let branches = git::branches(&repo).unwrap_or_default();
                let log = git::log_of(&repo, branch.as_deref(), has_upstream);
                done(log.map(|log| (branches, log)).map_err(|e| e.to_string()))
            }),
            Host::Remote(remote) => {
                let link = remote.link.clone();
                let repo = repo.to_string_lossy().into_owned();
                let request = Request::Branches { repo: repo.clone() };
                remote.request(request, move |result| {
                    let branches: Branches = json(result).unwrap_or_default();
                    let request = Request::Log {
                        repo,
                        branch,
                        has_upstream,
                    };
                    send(&link, request, move |result| {
                        done(json(result).map(|log| (branches, log)))
                    });
                });
            }
        }
    }

    pub fn transcripts(&self, done: Done<Vec<TranscriptSummary>>) {
        match self {
            Host::Local {
                transcripts,
                project_dir,
            } => {
                let (transcripts, project_dir) = (transcripts.clone(), project_dir.clone());
                spawn(move || done(transcripts.list(&project_dir).map_err(|e| e.to_string())));
            }
            Host::Remote(remote) => {
                let request = Request::Transcripts {
                    workspace: remote.agent_id.clone(),
                };
                remote.request(request, move |result| {
                    done(match result {
                        Ok(Response::Transcripts { items }) => Ok(items
                            .into_iter()
                            .map(|item| TranscriptSummary {
                                id: item.id,
                                title: item.title,
                                first_message: item.first_message,
                                modified: UNIX_EPOCH
                                    + Duration::from_millis(item.modified.max(0) as u64),
                            })
                            .collect()),
                        Ok(other) => Err(format!("unexpected answer {other:?}")),
                        Err(error) => Err(error),
                    })
                });
            }
        }
    }

    /// The plan of a conversation; none when it has no plan (or the agent
    /// is older than 0.3.2 and does not know the request).
    pub fn plan(&self, claude_id: String, done: Done<Option<Plan>>) {
        match self {
            Host::Local {
                transcripts,
                project_dir,
            } => {
                let (transcripts, project_dir) = (transcripts.clone(), project_dir.clone());
                spawn(move || {
                    done(Ok(transcripts.plan(
                        &claude::config_dir(),
                        &project_dir,
                        &claude_id,
                    )))
                });
            }
            Host::Remote(remote) => {
                let request = Request::Plan {
                    workspace: remote.agent_id.clone(),
                    claude_id,
                };
                remote.request(request, move |result| {
                    done(match result {
                        Ok(Response::Plan { path, .. }) if path.is_empty() => Ok(None),
                        Ok(Response::Plan { path, text }) => Ok(Some(Plan { path, text })),
                        Ok(other) => Err(format!("unexpected answer {other:?}")),
                        Err(error) => Err(error),
                    })
                });
            }
        }
    }

    pub fn title(&self, claude_id: String, done: Done<String>) {
        match self {
            Host::Local {
                transcripts,
                project_dir,
            } => {
                let (transcripts, project_dir) = (transcripts.clone(), project_dir.clone());
                spawn(move || done(Ok(transcripts.title(&project_dir, &claude_id))));
            }
            Host::Remote(remote) => {
                let request = Request::Title {
                    workspace: remote.agent_id.clone(),
                    claude_id,
                };
                remote.request(request, move |result| {
                    done(match result {
                        Ok(Response::Title { title }) => Ok(title),
                        Ok(other) => Err(format!("unexpected answer {other:?}")),
                        Err(error) => Err(error),
                    })
                });
            }
        }
    }
}
