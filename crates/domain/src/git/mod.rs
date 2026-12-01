//! Git data as RepoHive reads it; parsing only, no processes.

pub mod diff;
pub mod graph;
pub mod status;

pub use status::{BranchInfo, ChangeStatus, FileChange, RepoStatus, parse_status};

/// How a folder with `.git` relates to other repositories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RepoKind {
    /// `.git` is a directory.
    Repo,
    /// `.git` is a file pointing into another repository's `modules/`.
    Submodule,
    /// `.git` is a file pointing elsewhere.
    Worktree,
}

impl RepoKind {
    pub fn code(self) -> &'static str {
        match self {
            RepoKind::Repo => "repo",
            RepoKind::Submodule => "submodule",
            RepoKind::Worktree => "worktree",
        }
    }
}

/// Folders the repository scan does not enter by default.
pub const DEFAULT_SKIP_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    "target",
    "build",
    "dist",
    "out",
    ".gradle",
    ".idea",
    ".vs",
    ".vscode",
    ".venv",
    "__pycache__",
];

pub const DEFAULT_SCAN_DEPTH: u32 = 5;

/// Patterns of ignored files that are never listed, because they tend to
/// hold secrets.
pub const DEFAULT_IGNORED_EXCLUDES: &[&str] = &[
    "*.env",
    ".env*",
    "*secret*",
    "*.key",
    "*.pem",
    "*.p12",
    "*.pfx",
    "*credential*",
];

/// The sessions that edited a change. `edited` maps session keys to the
/// absolute paths (with `/` separators) the session edited. A directory or a
/// submodule belongs to a session that edited something inside it.
pub fn owners<'a>(
    repo_path: &str,
    change: &FileChange,
    edited: impl IntoIterator<Item = (&'a str, &'a [String])>,
) -> Vec<String> {
    let base = repo_path.trim_end_matches('/');
    let absolute = |relative: &str| format!("{base}/{}", relative.trim_end_matches('/'));
    let target = absolute(&change.path);
    let original = change.orig_path.as_deref().map(absolute);
    let is_container = change.submodule || change.path.ends_with('/');
    let mut keys: Vec<String> = edited
        .into_iter()
        .filter(|(_, files)| {
            files.iter().any(|file| {
                let file = file.as_str();
                if is_container {
                    file == target
                        || file
                            .strip_prefix(&target)
                            .is_some_and(|rest| rest.starts_with('/'))
                } else {
                    file == target || original.as_deref() == Some(file)
                }
            })
        })
        .map(|(key, _)| key.to_owned())
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(path: &str, submodule: bool) -> FileChange {
        FileChange {
            path: path.into(),
            orig_path: None,
            status: ChangeStatus::Modified,
            submodule,
        }
    }

    #[test]
    fn owners_of_files_and_folders() {
        let a = vec!["/ws/svc/src/main.rs".to_owned()];
        let b = vec![
            "/ws/svc/vendor/lib/x.c".to_owned(),
            "/ws/svc/new/one.txt".to_owned(),
        ];
        let edited = || vec![("a", a.as_slice()), ("b", b.as_slice())];
        assert_eq!(
            owners("/ws/svc", &change("src/main.rs", false), edited()),
            ["a"]
        );
        assert_eq!(
            owners("/ws/svc", &change("vendor/lib", true), edited()),
            ["b"]
        );
        assert_eq!(owners("/ws/svc", &change("new/", false), edited()), ["b"]);
        assert!(owners("/ws/svc", &change("src/main.rs.bak", false), edited()).is_empty());
        assert!(owners("/ws/svc", &change("vendor/li", true), edited()).is_empty());
    }
}
