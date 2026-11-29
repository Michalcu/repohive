//! The git overview of a workspace: computed on a worker thread, then turned
//! into rows for the user interface.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use domain::git::{ChangeStatus, FileChange, owners};
use domain::workspans::WorkLog;
use infrastructure::claude::TranscriptIndex;
use infrastructure::git::{self, Repo};
use slint::SharedString;

use crate::GitRow;

/// Ignored files are listed while they are this recent.
const IGNORED_WINDOW: Duration = Duration::from_secs(24 * 3600);

/// What the worker needs to know.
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

#[derive(Debug, Clone)]
pub struct ChangeView {
    pub change: FileChange,
    pub sessions: Vec<String>,
    pub guessed: bool,
}

#[derive(Debug, Clone)]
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

#[derive(Debug, Clone, Default)]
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
                && let Ok(modified) =
                    std::fs::metadata(state.repo.path.join(change.path.trim_end_matches('/')))
                        .and_then(|metadata| metadata.modified())
            {
                sessions = request.work_log.working_at(modified);
                guessed = !sessions.is_empty();
            }
            changes.push(ChangeView {
                change: change.clone(),
                sessions,
                guessed,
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

/// How rows are filtered.
pub struct RowFilter<'a> {
    /// Show only files of this session (and only repositories that have some).
    pub session: Option<&'a str>,
    pub only_changed: bool,
    pub selected: Option<(usize, usize)>,
    /// Session names by key.
    pub names: &'a HashMap<String, String>,
    pub root_label: SharedString,
    /// Repositories whose files are shown; `None` shows all.
    pub expanded: Option<&'a HashSet<PathBuf>>,
}

pub fn rows(overview: &Overview, filter: &RowFilter) -> Vec<GitRow> {
    let mut rows = Vec::new();
    let mut current_group: Option<&str> = None;
    for (repo_index, repo) in overview.repos.iter().enumerate() {
        let files: Vec<(usize, &ChangeView)> = repo
            .changes
            .iter()
            .enumerate()
            .filter(|(_, change)| {
                filter
                    .session
                    .is_none_or(|key| change.sessions.iter().any(|owner| owner == key))
            })
            .collect();
        if filter.session.is_some() && files.is_empty() {
            continue;
        }
        if filter.only_changed && repo.changes.is_empty() && repo.error.is_none() {
            continue;
        }
        let group = repo.repo.group.as_str();
        if !group.is_empty() && current_group != Some(group) {
            rows.push(GitRow {
                row_kind: "group".into(),
                repo: repo_index as i32,
                file: -1,
                text: format!("{group}/").into(),
                ..Default::default()
            });
        }
        current_group = Some(group);
        let name = if repo.repo.rel.is_empty() {
            filter.root_label.clone()
        } else if group.is_empty() || repo.repo.rel == group {
            repo.repo.rel.clone().into()
        } else {
            repo.repo.rel[group.len() + 1..].to_owned().into()
        };
        let expanded = filter
            .expanded
            .is_none_or(|set| set.contains(&repo.repo.path));
        let change_count = files.len() as i32;
        rows.push(GitRow {
            row_kind: "repo".into(),
            repo: repo_index as i32,
            file: -1,
            text: name,
            detail: repo.repo.rel.clone().into(),
            repo_kind: repo.repo.kind.code().into(),
            branch: repo
                .branch
                .clone()
                .unwrap_or_else(|| repo.short_oid.clone())
                .into(),
            detached: repo.branch.is_none(),
            ahead: repo.ahead as i32,
            behind: repo.behind as i32,
            has_upstream: repo.has_upstream,
            change_count,
            error: repo.error.clone().unwrap_or_default().into(),
            expanded,
            ..Default::default()
        });
        if !expanded {
            continue;
        }
        for (file_index, change) in files {
            let names: Vec<&str> = change
                .sessions
                .iter()
                .filter_map(|key| filter.names.get(key).map(String::as_str))
                .collect();
            let text = match &change.change.orig_path {
                Some(original) => format!("{original} → {}", change.change.path),
                None => change.change.path.clone(),
            };
            rows.push(GitRow {
                row_kind: "file".into(),
                repo: repo_index as i32,
                file: file_index as i32,
                text: text.into(),
                status: change.change.status.code().into(),
                letter: change.change.status.letter().into(),
                submodule: change.change.submodule,
                sessions: names.join(", ").into(),
                guessed: change.guessed,
                selected: filter.selected == Some((repo_index, file_index)),
                ..Default::default()
            });
        }
    }
    rows
}
