//! The git overview of a workspace: every repository with its changes and
//! the sessions they belong to. Computed where the workspace is, here or by
//! the agent on another computer.

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use domain::git::diff::LineCount;
use domain::git::{ChangeStatus, FileChange, owners};
use domain::workspans::WorkLog;

use crate::claude::TranscriptIndex;
use crate::git::{self, Repo};

/// Ignored files are listed while they are this recent.
const IGNORED_WINDOW: Duration = Duration::from_secs(24 * 3600);

/// What the worker needs to know.
#[derive(Debug, Clone)]
pub struct OverviewRequest {
    pub root: PathBuf,
    pub project_dir: PathBuf,
    pub depth: u32,
    pub skip_dirs: Vec<String>,
    pub show_ignored: bool,
    pub ignored_excludes: Vec<String>,
    /// Session key and Claude session ID of every item in the tree.
    pub sessions: Vec<(String, String)>,
    pub work_log: WorkLog,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ChangeView {
    pub change: FileChange,
    pub sessions: Vec<String>,
    pub guessed: bool,
    /// Lines added and removed; none for binary or large files, folders,
    /// submodules, ignored files, and from agents before 0.2.5.
    #[serde(default)]
    pub lines: Option<LineCount>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RepoView {
    pub repo: Repo,
    pub branch: Option<String>,
    pub short_oid: String,
    pub has_head: bool,
    pub has_upstream: bool,
    pub ahead: u32,
    pub behind: u32,
    pub changes: Vec<ChangeView>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Overview {
    pub repos: Vec<RepoView>,
    pub duration: Duration,
}

impl Overview {
    pub fn changed_repos(&self) -> usize {
        self.repos
            .iter()
            .filter(|repo| !repo.changes.is_empty())
            .count()
    }
}

pub fn compute(
    request: OverviewRequest,
    transcripts: &TranscriptIndex,
) -> Result<Overview, String> {
    let started = Instant::now();
    let repos = git::scan(&request.root, request.depth, &request.skip_dirs)
        .map_err(|error| error.to_string())?;
    let states = git::status_all(&repos, request.show_ignored);

    let edited: Vec<(String, Vec<String>)> = request
        .sessions
        .iter()
        .map(|(key, claude_id)| {
            (
                key.clone(),
                transcripts.edited_files(&request.project_dir, claude_id),
            )
        })
        .filter(|(_, files)| !files.is_empty())
        .collect();
    let edited_refs = || {
        edited
            .iter()
            .map(|(key, files)| (key.as_str(), files.as_slice()))
    };
    let excludes = git::glob_set(&request.ignored_excludes);
    let since = SystemTime::now() - IGNORED_WINDOW;

    let mut views = Vec::with_capacity(states.len());
    for state in states {
        let repo_path = git::slash_path(&state.repo.path);
        let mut changes = Vec::new();
        for change in &state.status.changes {
            let mut sessions = owners(&repo_path, change, edited_refs());
            let mut guessed = false;
            if sessions.is_empty()
                && !change.submodule
                && let Some(modified) =
                    changed_at(&state.repo.path.join(change.path.trim_end_matches('/')))
            {
                sessions = request.work_log.working_at(modified);
                guessed = !sessions.is_empty();
            }
            changes.push(ChangeView {
                change: change.clone(),
                sessions,
                guessed,
                lines: state.lines.get(&change.path).copied(),
            });
        }
        if request.show_ignored {
            for file in git::recent_ignored(
                &state.repo.path,
                &state.status.ignored,
                since,
                &excludes,
                &request.skip_dirs,
            ) {
                let change = FileChange {
                    path: file.path.clone(),
                    orig_path: None,
                    status: ChangeStatus::Ignored,
                    submodule: false,
                };
                let mut sessions = owners(&repo_path, &change, edited_refs());
                let mut guessed = false;
                if sessions.is_empty() {
                    sessions = request.work_log.working_at(file.modified);
                    guessed = !sessions.is_empty();
                }
                changes.push(ChangeView {
                    change,
                    sessions,
                    guessed,
                    lines: None,
                });
            }
        }
        let oid = state.status.branch.oid.clone().unwrap_or_default();
        views.push(RepoView {
            branch: state.status.branch.head.clone(),
            short_oid: oid.chars().take(8).collect(),
            has_head: state.status.branch.oid.is_some(),
            has_upstream: state.status.branch.upstream.is_some(),
            ahead: state.status.branch.ahead,
            behind: state.status.branch.behind,
            changes,
            error: state.error.clone(),
            repo: state.repo,
        });
    }
    Ok(Overview {
        repos: views,
        duration: started.elapsed(),
    })
}

/// When a file changed; for a deleted file, when its folder last changed
/// (deleting a file updates the folder).
fn changed_at(path: &std::path::Path) -> Option<SystemTime> {
    if let Ok(modified) = std::fs::symlink_metadata(path).and_then(|metadata| metadata.modified()) {
        return Some(modified);
    }
    let mut parent = path.parent();
    while let Some(dir) = parent {
        if let Ok(modified) = std::fs::metadata(dir).and_then(|metadata| metadata.modified()) {
            return Some(modified);
        }
        parent = dir.parent();
    }
    None
}
