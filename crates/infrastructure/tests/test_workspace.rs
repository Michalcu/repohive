//! Runs the scan, status, diff and log against the workspace made by
//! `scripts/make-test-workspace.sh` and compares them with plain git.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use domain::git::{ChangeStatus, DEFAULT_SKIP_DIRS, RepoKind};
use infrastructure::git;

fn make_workspace() -> Option<PathBuf> {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("git is missing; skipped");
        return None;
    }
    let dir = std::env::temp_dir().join(format!("repohive-ws-{}", uuid::Uuid::new_v4()));
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/make-test-workspace.sh");
    let status = Command::new("bash")
        .arg(script)
        .arg(&dir)
        .output()
        .expect("bash");
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    Some(dir)
}

fn plain_git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn skip_dirs() -> Vec<String> {
    DEFAULT_SKIP_DIRS
        .iter()
        .map(|dir| dir.to_string())
        .collect()
}

#[test]
fn overview_matches_plain_git() {
    let Some(root) = make_workspace() else { return };
    let before: Vec<String> = ["", "services/api", "libs/core"]
        .iter()
        .map(|rel| plain_git(&root.join(rel), &["status", "--porcelain=v2", "--branch"]))
        .collect();

    let repos = git::scan(&root, 5, &skip_dirs()).unwrap();
    let found: Vec<(&str, RepoKind)> = repos
        .iter()
        .map(|repo| (repo.rel.as_str(), repo.kind))
        .collect();
    assert_eq!(
        found,
        [
            ("", RepoKind::Repo),
            ("libs/core", RepoKind::Repo),
            ("libs/core/vendor/lib#stable", RepoKind::Submodule),
            ("services/api", RepoKind::Repo),
            ("services/api-release", RepoKind::Worktree),
            ("services/web app", RepoKind::Repo),
        ]
    );
    assert_eq!(repos[3].group, "services");

    let states = git::status_all(&repos, true);
    for state in &states {
        assert!(state.error.is_none(), "{:?}", state.error);
        let branch = plain_git(&state.repo.path, &["branch", "--show-current"]);
        assert_eq!(
            state.status.branch.head.as_deref().unwrap_or(""),
            branch.trim(),
            "{}",
            state.repo.rel
        );
        let count = plain_git(
            &state.repo.path,
            &["status", "--porcelain", "--untracked-files=all"],
        )
        .lines()
        .count();
        assert_eq!(state.status.changes.len(), count, "{}", state.repo.rel);
    }

    // The root shows its own change only, never the nested repositories.
    let root_state = &states[0];
    let paths: Vec<&str> = root_state
        .status
        .changes
        .iter()
        .map(|c| c.path.as_str())
        .collect();
    assert_eq!(paths, ["README.md"]);
    assert!(
        root_state
            .status
            .ignored
            .iter()
            .all(|path| !path.starts_with("services"))
    );

    let api = states
        .iter()
        .find(|s| s.repo.rel == "services/api")
        .unwrap();
    assert_eq!((api.status.branch.ahead, api.status.branch.behind), (2, 1));
    let renamed = api
        .status
        .changes
        .iter()
        .find(|c| c.status == ChangeStatus::Renamed)
        .unwrap();
    assert_eq!(renamed.path, "README#api.md");
    assert!(api.lines.contains_key("README#api.md"), "{:?}", api.lines);
    let diff = git::diff(&api.repo.path, renamed, true).unwrap();
    assert!(
        diff.lines
            .iter()
            .any(|line| line.text.contains("README#api.md"))
    );

    let core = states.iter().find(|s| s.repo.rel == "libs/core").unwrap();
    let submodule = core.status.changes.iter().find(|c| c.submodule).unwrap();
    assert!(!core.lines.contains_key(&submodule.path));
    assert_eq!(submodule.path, "vendor/lib#stable");
    let diff = git::diff(&core.repo.path, submodule, true).unwrap();
    assert!(
        diff.lines
            .iter()
            .any(|line| line.text.contains("Local lib change")),
        "{:?}",
        diff.lines
    );
    let lib = states
        .iter()
        .find(|s| s.repo.kind == RepoKind::Submodule)
        .unwrap();
    assert!(lib.status.branch.head.is_none(), "detached");

    let web = states
        .iter()
        .find(|s| s.repo.rel == "services/web app")
        .unwrap();
    let untracked = &web.status.changes[0];
    let diff = git::diff(&web.repo.path, untracked, true).unwrap();
    assert_eq!(diff.lines.last().unwrap().text, "+body{}");
    let count = web.lines[&untracked.path];
    assert_eq!(
        (count.added, count.removed),
        (diff.lines.len() as u32 - 1, 0)
    );

    let log = git::log(&api.repo.path, true, true).unwrap();
    let places: Vec<git::CommitPlace> = log.commits.iter().map(|c| c.place).collect();
    assert_eq!(
        places
            .iter()
            .filter(|p| **p == git::CommitPlace::Local)
            .count(),
        2
    );
    assert_eq!(
        places
            .iter()
            .filter(|p| **p == git::CommitPlace::Remote)
            .count(),
        1
    );
    assert!(
        log.graph.iter().any(|row| row.width >= 2),
        "the merge widens the graph"
    );

    let branches = git::branches(&api.repo.path).unwrap();
    assert!(
        branches.local.contains(&"feature/login".to_owned()),
        "{branches:?}"
    );
    assert!(branches.local.contains(&"main".to_owned()));
    assert!(
        branches.remote.contains(&"origin/feature/login".to_owned()),
        "{branches:?}"
    );
    assert!(branches.remote.iter().all(|name| !name.ends_with("/HEAD")));
    let main_log = git::log_of(&api.repo.path, Some("main"), false).unwrap();
    assert_eq!(main_log.commits[0].subject, "Merge topic");
    assert!(git::log_of(&api.repo.path, Some("--all"), false).is_err());

    let since = SystemTime::now() - Duration::from_secs(3600);
    let excludes = git::glob_set(
        &domain::git::DEFAULT_IGNORED_EXCLUDES
            .iter()
            .map(|p| p.to_string())
            .collect::<Vec<_>>(),
    );
    let ignored = git::recent_ignored(
        &root,
        &root_state.status.ignored,
        since,
        &excludes,
        &skip_dirs(),
    );
    let ignored: Vec<&str> = ignored.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(
        ignored,
        ["build-output/gen.txt"],
        "secrets are excluded, nested repos skipped"
    );

    let after: Vec<String> = ["", "services/api", "libs/core"]
        .iter()
        .map(|rel| plain_git(&root.join(rel), &["status", "--porcelain=v2", "--branch"]))
        .collect();
    assert_eq!(before, after, "reading must not change the repositories");
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(root.with_file_name(format!(
        "{}-remotes",
        root.file_name().unwrap().to_string_lossy()
    )));
}
