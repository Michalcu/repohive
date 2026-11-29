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

/// The last folder of a relative path as the name, and the folders before it.
fn split_name(rel: &str) -> (SharedString, String) {
    match rel.rsplit_once('/') {
        Some((folder, name)) => (name.into(), format!("{folder}/")),
        None => (rel.into(), String::new()),
    }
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
    /// Lower-case words that must all appear in the path of a repository or
    /// of a changed file (relative to the workspace).
    pub search: &'a [String],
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
        let matches = |text: &str| {
            let text = text.to_lowercase();
            filter
                .search
                .iter()
                .all(|word| text.contains(word.as_str()))
        };
        let repo_text = if repo.repo.rel.is_empty() {
            filter.root_label.to_string()
        } else {
            repo.repo.rel.clone()
        };
        // A matching repository keeps all its files; otherwise only files
        // whose path matches are shown, and the repository opens for them.
        let mut force_open = false;
        let files = if filter.search.is_empty() || matches(&repo_text) {
            files
        } else {
            let found: Vec<(usize, &ChangeView)> = files
                .into_iter()
                .filter(|(_, change)| matches(&format!("{repo_text}/{}", change.change.path)))
                .collect();
            if found.is_empty() {
                continue;
            }
            force_open = true;
            found
        };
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
        let within_group = if repo.repo.rel.is_empty() || group.is_empty() || repo.repo.rel == group
        {
            repo.repo.rel.as_str()
        } else {
            &repo.repo.rel[group.len() + 1..]
        };
        let (name, folder) = if repo.repo.rel.is_empty() {
            (filter.root_label.clone(), String::new())
        } else {
            split_name(within_group)
        };
        let expanded = force_open
            || filter
                .expanded
                .is_none_or(|set| set.contains(&repo.repo.path));
        let change_count = files.len() as i32;
        rows.push(GitRow {
            row_kind: "repo".into(),
            repo: repo_index as i32,
            file: -1,
            text: name,
            folder: folder.into(),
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

#[derive(Default)]
struct Folder<'a> {
    folders: std::collections::BTreeMap<String, Folder<'a>>,
    files: Vec<(String, usize, &'a ChangeView)>,
}

impl<'a> Folder<'a> {
    fn insert(&mut self, parts: &[&str], file_index: usize, change: &'a ChangeView) {
        match parts {
            [] => {}
            [name] => self.files.push((name.to_string(), file_index, change)),
            [folder, rest @ ..] => self
                .folders
                .entry(folder.to_string())
                .or_default()
                .insert(rest, file_index, change),
        }
    }
}

/// The changes of one session as a tree: repositories, folders and files.
/// Folders with a single subfolder and no files are joined into one row.
/// `collapsed` holds keys of repositories (their path) and folders
/// (`<repo path>/<folder>`) whose content is hidden.
pub fn session_tree(
    overview: &Overview,
    session: &str,
    selected: Option<(usize, usize)>,
    collapsed: &HashSet<String>,
    root_label: SharedString,
) -> Vec<GitRow> {
    let mut rows = Vec::new();
    for (repo_index, repo) in overview.repos.iter().enumerate() {
        let mut tree = Folder::default();
        let mut count = 0;
        for (file_index, change) in repo.changes.iter().enumerate() {
            if change.sessions.iter().any(|owner| owner == session) {
                let path = change.change.path.trim_end_matches('/');
                let parts: Vec<&str> = path.split('/').collect();
                tree.insert(&parts, file_index, change);
                count += 1;
            }
        }
        if count == 0 {
            continue;
        }
        let repo_key = git::slash_path(&repo.repo.path);
        let expanded = !collapsed.contains(&repo_key);
        rows.push(GitRow {
            row_kind: "repo".into(),
            repo: repo_index as i32,
            file: -1,
            text: if repo.repo.rel.is_empty() {
                root_label.clone()
            } else {
                split_name(&repo.repo.rel).0
            },
            folder: split_name(&repo.repo.rel).1.into(),
            detail: repo_key.clone().into(),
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
            change_count: count,
            expanded,
            ..Default::default()
        });
        if expanded {
            emit_folder(
                &tree, repo_index, &repo_key, "", 1, selected, collapsed, &mut rows,
            );
        }
    }
    rows
}

#[allow(clippy::too_many_arguments)]
fn emit_folder(
    folder: &Folder,
    repo_index: usize,
    repo_key: &str,
    prefix: &str,
    depth: i32,
    selected: Option<(usize, usize)>,
    collapsed: &HashSet<String>,
    rows: &mut Vec<GitRow>,
) {
    for (name, child) in &folder.folders {
        let mut label = name.clone();
        let mut node = child;
        while node.files.is_empty() && node.folders.len() == 1 {
            let (next_name, next) = node.folders.iter().next().expect("one folder");
            label = format!("{label}/{next_name}");
            node = next;
        }
        let path = if prefix.is_empty() {
            label.clone()
        } else {
            format!("{prefix}/{label}")
        };
        let key = format!("{repo_key}/{path}");
        let expanded = !collapsed.contains(&key);
        rows.push(GitRow {
            row_kind: "folder".into(),
            repo: repo_index as i32,
            file: -1,
            text: label.into(),
            detail: key.into(),
            depth,
            expanded,
            ..Default::default()
        });
        if expanded {
            emit_folder(
                node,
                repo_index,
                repo_key,
                &path,
                depth + 1,
                selected,
                collapsed,
                rows,
            );
        }
    }
    let mut files: Vec<&(String, usize, &ChangeView)> = folder.files.iter().collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, file_index, change) in files {
        let mut text = name.clone();
        if change.change.path.ends_with('/') {
            text.push('/');
        }
        if let Some(original) = &change.change.orig_path {
            let original = original.rsplit('/').next().unwrap_or(original);
            if original != name {
                text = format!("{text} ← {original}");
            }
        }
        rows.push(GitRow {
            row_kind: "file".into(),
            repo: repo_index as i32,
            file: *file_index as i32,
            text: text.into(),
            detail: change.change.path.clone().into(),
            status: change.change.status.code().into(),
            letter: change.change.status.letter().into(),
            submodule: change.change.submodule,
            guessed: change.guessed,
            selected: selected == Some((repo_index, *file_index)),
            depth,
            ..Default::default()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::git::{ChangeStatus, RepoKind};

    fn change(path: &str, owner: &str) -> ChangeView {
        ChangeView {
            change: FileChange {
                path: path.into(),
                orig_path: None,
                status: ChangeStatus::Modified,
                submodule: false,
            },
            sessions: vec![owner.into()],
            guessed: false,
        }
    }

    fn overview() -> Overview {
        Overview {
            repos: vec![RepoView {
                repo: Repo {
                    path: "/ws/api".into(),
                    rel: "api".into(),
                    group: "api".into(),
                    kind: RepoKind::Repo,
                },
                branch: Some("main".into()),
                short_oid: String::new(),
                has_head: true,
                has_upstream: false,
                ahead: 0,
                behind: 0,
                changes: vec![
                    change("src/handlers/user/create.rs", "a"),
                    change("src/handlers/user/delete.rs", "a"),
                    change("src/lib.rs", "a"),
                    change("README.md", "b"),
                ],
                error: None,
            }],
            duration: Duration::ZERO,
        }
    }

    fn summary(rows: &[GitRow]) -> Vec<(String, i32, String)> {
        rows.iter()
            .map(|row| (row.row_kind.to_string(), row.depth, row.text.to_string()))
            .collect()
    }

    #[test]
    fn search_matches_repositories_or_files() {
        let names = HashMap::new();
        let collapsed = HashSet::new();
        let rows_for = |search: &[&str]| {
            let search: Vec<String> = search.iter().map(|word| word.to_string()).collect();
            let filter = RowFilter {
                session: None,
                only_changed: true,
                selected: None,
                names: &names,
                root_label: "root".into(),
                expanded: Some(&collapsed),
                search: &search,
            };
            summary(&rows(&overview(), &filter))
                .into_iter()
                .filter(|(kind, _, _)| kind != "group")
                .collect::<Vec<_>>()
        };
        // The repository name matches: shown collapsed as usual.
        assert_eq!(rows_for(&["api"]).len(), 1);
        // A file path matches: the repository opens with that file only.
        let found = rows_for(&["handlers", "delete"]);
        assert_eq!(found.len(), 2);
        assert_eq!(found[1].2, "src/handlers/user/delete.rs");
        assert!(rows_for(&["nothing"]).is_empty());
    }

    #[test]
    fn session_tree_joins_single_folders_and_skips_other_sessions() {
        let rows = session_tree(&overview(), "a", None, &HashSet::new(), "root".into());
        let expected = [
            ("repo", 0, "api"),
            ("folder", 1, "src"),
            ("folder", 2, "handlers/user"),
            ("file", 3, "create.rs"),
            ("file", 3, "delete.rs"),
            ("file", 2, "lib.rs"),
        ];
        let expected: Vec<(String, i32, String)> = expected
            .iter()
            .map(|(k, d, t)| (k.to_string(), *d, t.to_string()))
            .collect();
        assert_eq!(summary(&rows), expected);
        assert_eq!(rows[0].change_count, 3);

        let collapsed: HashSet<String> = ["/ws/api/src/handlers/user".to_owned()].into();
        let rows = session_tree(&overview(), "a", None, &collapsed, "root".into());
        assert_eq!(rows.len(), 4, "the collapsed folder hides its files");
        assert!(
            session_tree(&overview(), "nobody", None, &HashSet::new(), "root".into()).is_empty()
        );
    }
}
