//! Reading git repositories. RepoHive never changes them: only the
//! subcommands in `ALLOWED_SUBCOMMANDS` run, always without optional locks.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

use domain::git::diff::{DiffLine, LineCount, added_file, parse_diff, parse_numstat};
use domain::git::graph::{GraphRow, layout};
use domain::git::{ChangeStatus, FileChange, RepoKind, RepoStatus, parse_status};
use globset::{Glob, GlobSet, GlobSetBuilder};

/// The only git subcommands the app runs; none of them changes a repository.
pub const ALLOWED_SUBCOMMANDS: &[&str] = &["status", "diff", "rev-parse", "log"];

/// At most this many git processes run at once.
pub const MAX_PARALLEL: usize = 8;

/// Diffs and file previews are cut at this size.
pub const MAX_DIFF_BYTES: usize = 400 * 1024;

const MAX_COMMITS: usize = 100;
const MAX_IGNORED_FILES: usize = 200;
/// New files whose lines are counted, per repository and refresh.
const MAX_COUNTED_FILES: usize = 300;
const MAX_IGNORED_VISITS: usize = 5000;

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("git subcommand `{0}` is not allowed")]
    NotAllowed(String),
    #[error("git could not be started: {0}")]
    Spawn(std::io::Error),
    #[error("{0}")]
    Failed(String),
}

/// Runs git in a repository. The first argument must be an allowed
/// subcommand; arguments are passed as they are, never through a shell.
pub fn run(repo: &Path, args: &[&str]) -> Result<Vec<u8>, GitError> {
    let subcommand = args.first().copied().unwrap_or_default();
    if !ALLOWED_SUBCOMMANDS.contains(&subcommand) {
        return Err(GitError::NotAllowed(subcommand.to_owned()));
    }
    let mut command = Command::new("git");
    command
        .args(["-c", "core.quotepath=false", "-c", "color.ui=false"])
        .args(args)
        .current_dir(repo)
        // Refreshing must not take the index lock while agents commit.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command.output().map_err(GitError::Spawn)?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(GitError::Failed(if message.is_empty() {
            format!("git {subcommand} failed")
        } else {
            message
        }));
    }
    Ok(output.stdout)
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Repo {
    pub path: PathBuf,
    /// Relative to the workspace, `/` separated; empty for the root.
    pub rel: String,
    /// First folder of `rel`; empty for the root repository.
    pub group: String,
    pub kind: RepoKind,
}

/// Finds every folder with `.git` down to `depth` levels below the root,
/// including repositories inside repositories (submodules). Symbolic links
/// are not followed.
pub fn scan(root: &Path, depth: u32, skip_dirs: &[String]) -> std::io::Result<Vec<Repo>> {
    std::fs::read_dir(root)?;
    let mut repos = Vec::new();
    visit(root, root, 0, depth, skip_dirs, &mut repos);
    repos.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(repos)
}

fn visit(
    root: &Path,
    dir: &Path,
    level: u32,
    depth: u32,
    skip_dirs: &[String],
    repos: &mut Vec<Repo>,
) {
    if let Some(kind) = repo_kind(dir) {
        let rel = relative(root, dir);
        let group = if rel.is_empty() {
            String::new()
        } else {
            rel.split('/').next().unwrap_or_default().to_owned()
        };
        repos.push(Repo {
            path: dir.to_path_buf(),
            rel,
            group,
            kind,
        });
    }
    if level >= depth {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name != ".git" && !skip_dirs.iter().any(|skip| skip == name.as_ref())
        })
        .map(|entry| entry.path())
        .collect();
    children.sort();
    for child in children {
        visit(root, &child, level + 1, depth, skip_dirs, repos);
    }
}

/// What kind of repository a folder is, judged by its `.git` entry.
pub fn repo_kind(dir: &Path) -> Option<RepoKind> {
    let dot_git = dir.join(".git");
    let metadata = std::fs::symlink_metadata(&dot_git).ok()?;
    if metadata.is_dir() {
        return Some(RepoKind::Repo);
    }
    if !metadata.is_file() {
        return None;
    }
    let content = std::fs::read_to_string(&dot_git).ok()?;
    let target = content
        .trim()
        .strip_prefix("gitdir:")?
        .trim()
        .replace('\\', "/");
    Some(if target.contains("/modules/") {
        RepoKind::Submodule
    } else {
        RepoKind::Worktree
    })
}

/// A path relative to the root with `/` separators.
pub fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .map(|rel| {
            rel.components()
                .map(|part| part.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_else(|_| path.to_string_lossy().into_owned())
}

/// A path with `/` separators for comparing with paths from transcripts.
pub fn slash_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RepoState {
    pub repo: Repo,
    pub status: RepoStatus,
    pub error: Option<String>,
    /// Lines added and removed per changed file (by its path).
    #[serde(default)]
    pub lines: HashMap<String, LineCount>,
}

/// Reads the state of one repository. Untracked or ignored entries that are
/// themselves repositories (`nested`) are left out: they have rows of their own.
pub fn status(repo: &Repo, show_ignored: bool, nested: &HashSet<PathBuf>) -> RepoState {
    let mut args = vec![
        "status",
        "--porcelain=v2",
        "--branch",
        "--untracked-files=all",
        "-z",
    ];
    if show_ignored {
        args.push("--ignored");
    }
    match run(&repo.path, &args) {
        Ok(output) => {
            let mut status = parse_status(&output);
            let is_nested = |path: &str| {
                let trimmed = path.trim_end_matches('/');
                nested.contains(&repo.path.join(trimmed))
            };
            status.changes.retain(|change| {
                !(change.status == ChangeStatus::Untracked && is_nested(&change.path))
            });
            status.ignored.retain(|path| !is_nested(path));
            let lines = line_counts(&repo.path, &status);
            RepoState {
                repo: repo.clone(),
                status,
                error: None,
                lines,
            }
        }
        Err(error) => RepoState {
            repo: repo.clone(),
            status: RepoStatus::default(),
            error: Some(error.to_string()),
            lines: HashMap::new(),
        },
    }
}

/// Lines added and removed in the changed files: tracked files by
/// `git diff --numstat` against HEAD, new files by counting their lines.
/// Binary and large files, folders and submodules get no count.
fn line_counts(repo: &Path, status: &RepoStatus) -> HashMap<String, LineCount> {
    let mut lines = HashMap::new();
    let tracked = status.changes.iter().any(|change| {
        !change.submodule
            && !matches!(
                change.status,
                ChangeStatus::Untracked | ChangeStatus::Ignored
            )
    });
    if tracked {
        let args: &[&str] = if status.branch.oid.is_some() {
            &["diff", "-M", "--numstat", "-z", "HEAD", "--"]
        } else {
            &["diff", "--cached", "--numstat", "-z", "--"]
        };
        if let Ok(output) = run(repo, args) {
            lines.extend(parse_numstat(&output));
        }
    }
    let untracked = status
        .changes
        .iter()
        .filter(|change| change.status == ChangeStatus::Untracked && !change.path.ends_with('/'))
        .take(MAX_COUNTED_FILES);
    for change in untracked {
        if let Some(count) = count_lines(&repo.join(&change.path)) {
            lines.insert(change.path.clone(), count);
        }
    }
    for change in &status.changes {
        if change.submodule {
            lines.remove(&change.path);
        }
    }
    lines
}

/// The lines of a new text file, as all added.
fn count_lines(path: &Path) -> Option<LineCount> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() as usize > MAX_DIFF_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes[..bytes.len().min(8000)].contains(&0) {
        return None;
    }
    let mut added = bytes.iter().filter(|byte| **byte == b'\n').count() as u32;
    if bytes.last().is_some_and(|byte| *byte != b'\n') {
        added += 1;
    }
    Some(LineCount { added, removed: 0 })
}

/// Reads all repositories, at most `MAX_PARALLEL` at once, in the order given.
pub fn status_all(repos: &[Repo], show_ignored: bool) -> Vec<RepoState> {
    let nested: HashSet<PathBuf> = repos.iter().map(|repo| repo.path.clone()).collect();
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<RepoState>>> = Mutex::new(vec![None; repos.len()]);
    std::thread::scope(|scope| {
        for _ in 0..MAX_PARALLEL.min(repos.len()) {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(repo) = repos.get(index) else { break };
                    let state = status(repo, show_ignored, &nested);
                    results.lock().expect("results poisoned")[index] = Some(state);
                }
            });
        }
    });
    results
        .into_inner()
        .expect("results poisoned")
        .into_iter()
        .flatten()
        .collect()
}

pub fn glob_set(patterns: &[String]) -> GlobSet {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        if let Ok(glob) = Glob::new(pattern) {
            builder.add(glob);
        }
    }
    builder.build().unwrap_or_else(|_| GlobSet::empty())
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct IgnoredFile {
    pub path: String,
    pub modified: SystemTime,
}

/// Ignored files changed since a moment; ignored directories are searched,
/// except nested repositories and skipped folders. Files matching `excludes`
/// (by name or relative path) are never listed.
pub fn recent_ignored(
    repo_path: &Path,
    ignored: &[String],
    since: SystemTime,
    excludes: &GlobSet,
    skip_dirs: &[String],
) -> Vec<IgnoredFile> {
    let mut found = Vec::new();
    let mut visits = 0usize;
    let excluded = |rel: &str| {
        let name = rel.rsplit('/').next().unwrap_or(rel);
        excludes.is_match(name) || excludes.is_match(rel)
    };
    for entry in ignored {
        if found.len() >= MAX_IGNORED_FILES || visits >= MAX_IGNORED_VISITS {
            break;
        }
        let path = repo_path.join(entry.trim_end_matches('/'));
        if entry.ends_with('/') {
            let mut stack = vec![path];
            while let Some(dir) = stack.pop() {
                if repo_kind(&dir).is_some() {
                    continue;
                }
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for item in entries.filter_map(Result::ok) {
                    visits += 1;
                    if visits >= MAX_IGNORED_VISITS || found.len() >= MAX_IGNORED_FILES {
                        break;
                    }
                    let Ok(kind) = item.file_type() else { continue };
                    let name = item.file_name().to_string_lossy().into_owned();
                    if kind.is_dir() {
                        if name != ".git" && !skip_dirs.contains(&name) {
                            stack.push(item.path());
                        }
                    } else if kind.is_file() {
                        let rel = relative(repo_path, &item.path());
                        if excluded(&rel) {
                            continue;
                        }
                        if let Ok(modified) = item.metadata().and_then(|m| m.modified())
                            && modified >= since
                        {
                            found.push(IgnoredFile {
                                path: rel,
                                modified,
                            });
                        }
                    }
                }
            }
        } else if !excluded(entry)
            && let Ok(metadata) = std::fs::symlink_metadata(&path)
            && metadata.is_file()
            && let Ok(modified) = metadata.modified()
            && modified >= since
        {
            found.push(IgnoredFile {
                path: entry.clone(),
                modified,
            });
        }
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DiffResult {
    pub lines: Vec<DiffLine>,
    /// Said instead of a diff (binary or large files) or after a cut one.
    pub note: Option<DiffNote>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DiffNote {
    Binary,
    TooLarge(u64),
    Truncated,
    Directory,
    Empty,
}

/// The diff of one changed file against HEAD (staged and unstaged together).
pub fn diff(repo: &Path, change: &FileChange, has_head: bool) -> Result<DiffResult, GitError> {
    match change.status {
        ChangeStatus::Untracked | ChangeStatus::Ignored => {
            return Ok(whole_file(repo, &change.path));
        }
        _ => {}
    }
    let mut args: Vec<&str> = if change.submodule {
        vec!["diff", "--submodule=log", "HEAD", "--"]
    } else if has_head {
        vec!["diff", "-M", "HEAD", "--"]
    } else {
        vec!["diff", "--cached", "--"]
    };
    if let Some(original) = change.orig_path.as_deref() {
        args.push(original);
    }
    args.push(&change.path);
    let output = run(repo, &args)?;
    let truncated = output.len() > MAX_DIFF_BYTES;
    let text = String::from_utf8_lossy(&output[..output.len().min(MAX_DIFF_BYTES)]);
    let lines = parse_diff(&text);
    let note = if truncated {
        Some(DiffNote::Truncated)
    } else if lines.is_empty() {
        Some(DiffNote::Empty)
    } else {
        None
    };
    Ok(DiffResult { lines, note })
}

fn whole_file(repo: &Path, rel: &str) -> DiffResult {
    let path = repo.join(rel.trim_end_matches('/'));
    let Ok(metadata) = std::fs::symlink_metadata(&path) else {
        return DiffResult {
            lines: Vec::new(),
            note: Some(DiffNote::Empty),
        };
    };
    if metadata.is_dir() {
        return DiffResult {
            lines: Vec::new(),
            note: Some(DiffNote::Directory),
        };
    }
    if metadata.len() as usize > MAX_DIFF_BYTES {
        return DiffResult {
            lines: Vec::new(),
            note: Some(DiffNote::TooLarge(metadata.len())),
        };
    }
    let Ok(bytes) = std::fs::read(&path) else {
        return DiffResult {
            lines: Vec::new(),
            note: Some(DiffNote::Empty),
        };
    };
    if bytes[..bytes.len().min(8000)].contains(&0) {
        return DiffResult {
            lines: Vec::new(),
            note: Some(DiffNote::Binary),
        };
    }
    DiffResult {
        lines: added_file(rel, &String::from_utf8_lossy(&bytes)),
        note: None,
    }
}

/// Where a commit is with respect to the upstream branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CommitPlace {
    /// Only local; a push would send it.
    Local,
    /// Only on the server (as of the last fetch).
    Remote,
    Shared,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Commit {
    pub hash: String,
    pub parents: Vec<String>,
    pub author: String,
    pub time: i64,
    pub refs: String,
    pub subject: String,
    pub place: CommitPlace,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CommitLog {
    pub commits: Vec<Commit>,
    pub graph: Vec<GraphRow>,
    pub has_upstream: bool,
}

/// Local and remote branches of a repository, sorted.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Branches {
    pub local: Vec<String>,
    pub remote: Vec<String>,
}

pub fn branches(repo: &Path) -> Result<Branches, GitError> {
    let list = |kind: &str| -> Result<Vec<String>, GitError> {
        let output = run(repo, &["rev-parse", "--symbolic", kind])?;
        let mut names: Vec<String> = String::from_utf8_lossy(&output)
            .lines()
            .map(str::trim)
            .filter(|name| !name.is_empty() && !name.ends_with("/HEAD"))
            .map(str::to_owned)
            .collect();
        names.sort();
        names.dedup();
        Ok(names)
    };
    Ok(Branches {
        local: list("--branches")?,
        remote: list("--remotes")?,
    })
}

/// The recent history of HEAD and its upstream, newest first.
pub fn log(repo: &Path, has_head: bool, has_upstream: bool) -> Result<CommitLog, GitError> {
    if !has_head {
        return Ok(CommitLog::default());
    }
    log_of(repo, None, has_upstream)
}

/// The recent history of a branch (`None` for HEAD) and of its upstream,
/// with commits only on one of them marked.
pub fn log_of(
    repo: &Path,
    branch: Option<&str>,
    head_has_upstream: bool,
) -> Result<CommitLog, GitError> {
    // Branch names never start with "-"; refuse anything that git could
    // read as an option.
    if branch.is_some_and(|name| name.starts_with('-') || name.is_empty()) {
        return Err(GitError::Failed("invalid branch name".into()));
    }
    let base = branch.unwrap_or("HEAD").to_owned();
    let upstream = match branch {
        None => head_has_upstream.then(|| "@{upstream}".to_owned()),
        Some(name) => {
            let candidate = format!("{name}@{{upstream}}");
            run(repo, &["rev-parse", "--verify", "--quiet", &candidate])
                .is_ok()
                .then_some(candidate)
        }
    };
    let has_upstream = upstream.is_some();
    let hashes = |range: &str| -> HashSet<String> {
        run(repo, &["log", "--format=%H", range])
            .map(|output| {
                String::from_utf8_lossy(&output)
                    .lines()
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    let (local, remote) = match &upstream {
        Some(up) => (
            hashes(&format!("{up}..{base}")),
            hashes(&format!("{base}..{up}")),
        ),
        None => (HashSet::new(), HashSet::new()),
    };
    let limit = format!("-n{MAX_COMMITS}");
    let mut args = vec![
        "log",
        &limit,
        "--topo-order",
        "--format=%H%x00%P%x00%an%x00%at%x00%D%x00%s%x1e",
        &base,
    ];
    if let Some(up) = &upstream {
        args.push(up);
    }
    let output = run(repo, &args)?;
    let text = String::from_utf8_lossy(&output);
    let commits: Vec<Commit> = text
        .split('\x1e')
        .filter_map(|record| {
            let record = record.trim_start_matches('\n');
            let mut fields = record.split('\0');
            let hash = fields.next()?.to_owned();
            if hash.is_empty() {
                return None;
            }
            let parents = fields
                .next()?
                .split_whitespace()
                .map(str::to_owned)
                .collect();
            let author = fields.next()?.to_owned();
            let time = fields.next()?.parse().unwrap_or(0);
            let refs = fields.next()?.to_owned();
            let subject = fields.next().unwrap_or_default().to_owned();
            let place = if local.contains(&hash) {
                CommitPlace::Local
            } else if remote.contains(&hash) {
                CommitPlace::Remote
            } else {
                CommitPlace::Shared
            };
            Some(Commit {
                hash,
                parents,
                author,
                time,
                refs,
                subject,
                place,
            })
        })
        .collect();
    let graph = layout(
        commits
            .iter()
            .map(|commit| (commit.hash.as_str(), commit.parents.as_slice())),
    );
    Ok(CommitLog {
        commits,
        graph,
        has_upstream,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_read_only_subcommands_are_allowed() {
        for forbidden in [
            "commit", "checkout", "stash", "add", "fetch", "push", "reset", "pull", "-c", "",
        ] {
            assert!(
                matches!(
                    run(Path::new("."), &[forbidden]),
                    Err(GitError::NotAllowed(_))
                ),
                "{forbidden}"
            );
        }
        assert_eq!(ALLOWED_SUBCOMMANDS, ["status", "diff", "rev-parse", "log"]);
    }

    #[test]
    fn source_runs_git_only_through_run() {
        // Every git process must go through `run`, which checks the list.
        let source = include_str!("git.rs");
        let spawns = source.matches(concat!("Command::new(", "\"git\")")).count();
        assert_eq!(spawns, 1);
    }
}
