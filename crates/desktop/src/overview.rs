//! The git overview of a workspace: computed on a worker thread, then turned
//! into rows for the user interface.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use infrastructure::git;
use slint::SharedString;

pub use infrastructure::overview::{ChangeView, Overview, OverviewRequest, RepoView};

use crate::GitRow;

/// The last folder of a relative path as the name, and the folders before it.
fn split_name(rel: &str) -> (SharedString, String) {
    match rel.rsplit_once('/') {
        Some((folder, name)) => (name.into(), format!("{folder}/")),
        None => (rel.into(), String::new()),
    }
}

/// Lines added and removed in some changes, and whether any of them has a
/// count at all.
fn line_sum<'a>(changes: impl IntoIterator<Item = &'a ChangeView>) -> (i32, i32, bool) {
    changes.into_iter().filter_map(|change| change.lines).fold(
        (0, 0, false),
        |(added, removed, _), lines| {
            (
                added.saturating_add(lines.added as i32),
                removed.saturating_add(lines.removed as i32),
                true,
            )
        },
    )
}

/// Height of a row in units of the base font size, as `ChangeList` draws it.
fn row_height(kind: &str) -> f32 {
    match kind {
        "group" => 2.2,
        "repo" => 2.4,
        _ => 1.9,
    }
}

/// Sets where each row starts.
fn place(rows: &mut [GitRow]) {
    let mut top = 0.0;
    for row in rows {
        row.top = top;
        top += row_height(&row.row_kind);
    }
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
        let (added, removed, has_lines) = line_sum(files.iter().map(|(_, change)| *change));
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
            added,
            removed,
            has_lines,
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
                added: change.lines.map_or(0, |lines| lines.added as i32),
                removed: change.lines.map_or(0, |lines| lines.removed as i32),
                has_lines: change.lines.is_some(),
                ..Default::default()
            });
        }
    }
    place(&mut rows);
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
        let mut owned = Vec::new();
        for (file_index, change) in repo.changes.iter().enumerate() {
            if change.sessions.iter().any(|owner| owner == session) {
                let path = change.change.path.trim_end_matches('/');
                let parts: Vec<&str> = path.split('/').collect();
                tree.insert(&parts, file_index, change);
                owned.push(change);
                count += 1;
            }
        }
        let (added, removed, has_lines) = line_sum(owned);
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
            added,
            removed,
            has_lines,
            ..Default::default()
        });
        if expanded {
            emit_folder(
                &tree, repo_index, &repo_key, "", 1, selected, collapsed, &mut rows,
            );
        }
    }
    place(&mut rows);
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
            added: change.lines.map_or(0, |lines| lines.added as i32),
            removed: change.lines.map_or(0, |lines| lines.removed as i32),
            has_lines: change.lines.is_some(),
            ..Default::default()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::git::{ChangeStatus, FileChange, RepoKind};
    use infrastructure::git::Repo;
    use std::time::Duration;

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
            lines: None,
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
    fn repositories_sum_the_lines_of_their_files() {
        let mut overview = overview();
        let lines = |added, removed| Some(domain::git::diff::LineCount { added, removed });
        overview.repos[0].changes[0].lines = lines(10, 2);
        overview.repos[0].changes[2].lines = lines(1, 0);
        overview.repos[0].changes[3].lines = lines(100, 100);
        let rows = session_tree(&overview, "a", None, &HashSet::new(), "root".into());
        assert_eq!(
            (rows[0].added, rows[0].removed, rows[0].has_lines),
            (11, 2, true)
        );
        let create = rows.iter().find(|row| row.text == "create.rs").unwrap();
        assert_eq!(
            (create.added, create.removed, create.has_lines),
            (10, 2, true)
        );
        let delete = rows.iter().find(|row| row.text == "delete.rs").unwrap();
        assert!(!delete.has_lines);
        let rows = session_tree(&overview, "b", None, &HashSet::new(), "root".into());
        assert_eq!((rows[0].added, rows[0].removed), (100, 100));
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
