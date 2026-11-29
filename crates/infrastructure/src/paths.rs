//! Where the app keeps its own data. Nothing is ever written into a
//! workspace.

use std::path::{Path, PathBuf};

use directories::ProjectDirs;

pub const APP_ID: &str = "repohive";

#[derive(Debug, Clone)]
pub struct AppPaths {
    /// `~/.config/repohive` on Linux, `%APPDATA%\repohive` on Windows.
    pub root: PathBuf,
}

impl AppPaths {
    /// The standard location; `REPOHIVE_CONFIG_DIR` overrides it (tests,
    /// trying the app without touching the real data).
    pub fn standard() -> Option<Self> {
        if let Some(dir) = std::env::var_os("REPOHIVE_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
            return Some(Self { root: dir.into() });
        }
        let dirs = ProjectDirs::from("", "", APP_ID)?;
        Some(Self {
            root: dirs.config_dir().to_path_buf(),
        })
    }

    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn config_file(&self) -> PathBuf {
        self.root.join("config.json")
    }

    /// Data of one workspace, keyed by its ID.
    pub fn workspace_dir(&self, workspace_id: &str) -> PathBuf {
        self.root.join("workspaces").join(workspace_id)
    }

    /// The Claude Code settings file passed to one session with `--settings`.
    pub fn session_settings(workspace_dir: &Path, key: &str) -> PathBuf {
        workspace_dir.join("settings").join(format!("{key}.json"))
    }
}

/// Writes a file through a temporary file and a rename, so that a crash never
/// leaves it half written.
pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let temporary = PathBuf::from(temporary);
    std::fs::write(&temporary, data)?;
    std::fs::rename(&temporary, path)
}
