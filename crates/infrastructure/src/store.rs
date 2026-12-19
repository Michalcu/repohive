//! The app configuration and the session tree of each workspace.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use domain::git::{DEFAULT_IGNORED_EXCLUDES, DEFAULT_SCAN_DEPTH, DEFAULT_SKIP_DIRS};
use domain::session::{DEFAULT_NAME, Session};
use domain::workspace::{plain_path, workspace_id};
use serde::{Deserialize, Serialize};

use crate::paths::write_atomic;

pub const DEFAULT_COMMAND: &str = "claude";

/// Where the app looks for updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateSource {
    /// The releases of the project on GitHub.
    Github,
    /// The server in `update_server` (e.g. one reachable only through a VPN).
    Server,
    Off,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct KnownWorkspace {
    pub path: String,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub last_opened_ms: i64,
    /// The size its window had when it was last closed.
    #[serde(default)]
    pub window: Option<WindowSize>,
}

/// A window size in logical pixels; a maximized window keeps the size it
/// returns to.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowSize {
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub maximized: bool,
}

/// Everything the user can set, plus the list of known workspaces.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Command that starts Claude Code, in the syntax of the user's shell.
    pub command: String,
    /// Extra arguments for every session, one per line in the settings.
    pub extra_args: Vec<String>,
    pub scan_depth: u32,
    pub skip_dirs: Vec<String>,
    pub show_ignored: bool,
    pub ignored_excludes: Vec<String>,
    pub scroll_speed: f32,
    pub font_size: u32,
    pub terminal_font_size: u32,
    /// Empty means automatic.
    pub terminal_font: String,
    /// "" (system), "en" or "cs".
    pub language: String,
    pub side_panel_width: f32,
    /// Width of the panel with a session's plan.
    pub plan_panel_width: f32,
    /// Height of the terminal with the workspace's shell.
    pub shell_panel_height: f32,
    /// A desktop notification when a session finishes or waits for the user.
    pub notifications: bool,
    /// Accent color as `#rrggbb`; empty follows the system.
    pub accent: String,
    /// `None` in configurations from before the choice existed; filled in
    /// when the configuration is loaded.
    #[serde(default)]
    pub update_source: Option<UpdateSource>,
    pub update_server: String,
    pub workspaces: Vec<KnownWorkspace>,
    /// Keyboard shortcuts that differ from the defaults: action id to keys
    /// like "Ctrl+Shift+K"; an empty list leaves the action without keys.
    pub shortcuts: std::collections::BTreeMap<String, Vec<String>>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            command: DEFAULT_COMMAND.to_owned(),
            extra_args: Vec::new(),
            scan_depth: DEFAULT_SCAN_DEPTH,
            skip_dirs: DEFAULT_SKIP_DIRS
                .iter()
                .map(|dir| dir.to_string())
                .collect(),
            show_ignored: false,
            ignored_excludes: DEFAULT_IGNORED_EXCLUDES
                .iter()
                .map(|p| p.to_string())
                .collect(),
            scroll_speed: 3.0,
            font_size: 14,
            terminal_font_size: 14,
            terminal_font: String::new(),
            language: String::new(),
            side_panel_width: 360.0,
            plan_panel_width: 520.0,
            shell_panel_height: 240.0,
            notifications: true,
            accent: String::new(),
            update_source: Some(UpdateSource::Github),
            update_server: String::new(),
            workspaces: Vec::new(),
            shortcuts: Default::default(),
        }
    }
}

pub const MIN_FONT_SIZE: u32 = 10;
pub const MAX_FONT_SIZE: u32 = 24;
pub const MIN_SCROLL_SPEED: f32 = 1.0;
pub const MAX_SCROLL_SPEED: f32 = 20.0;

impl Config {
    /// Brings values edited by hand back into their ranges.
    pub fn normalized(mut self) -> Self {
        if self.command.trim().is_empty() {
            self.command = DEFAULT_COMMAND.to_owned();
        }
        self.command = self.command.trim().to_owned();
        self.extra_args.retain(|arg| !arg.trim().is_empty());
        self.scan_depth = self.scan_depth.clamp(1, 12);
        self.font_size = self.font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        self.terminal_font_size = self.terminal_font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        self.scroll_speed = self.scroll_speed.clamp(MIN_SCROLL_SPEED, MAX_SCROLL_SPEED);
        self.side_panel_width = self.side_panel_width.clamp(220.0, 900.0);
        self.plan_panel_width = self.plan_panel_width.clamp(280.0, 1600.0);
        self.shell_panel_height = self.shell_panel_height.clamp(120.0, 2000.0);
        self.update_server = self.update_server.trim().to_owned();
        if self.update_source.is_none() {
            // Older configurations: a server that was set stays in use.
            self.update_source = Some(if self.update_server.is_empty() {
                UpdateSource::Github
            } else {
                UpdateSource::Server
            });
        }
        self
    }

    /// The address to check for updates, or `None` when checks are off.
    pub fn update_url(&self, github: &str) -> Option<String> {
        match self.update_source.unwrap_or(UpdateSource::Github) {
            UpdateSource::Github => Some(github.to_owned()),
            UpdateSource::Server if !self.update_server.trim().is_empty() => {
                Some(self.update_server.trim().to_owned())
            }
            UpdateSource::Server | UpdateSource::Off => None,
        }
    }

    pub fn known(&self, path: &str) -> Option<&KnownWorkspace> {
        self.workspaces.iter().find(|known| known.path == path)
    }
}

/// Loads the configuration; a missing file gives defaults, a broken one
/// gives defaults and a warning.
pub fn load_config(path: &Path) -> (Config, Option<String>) {
    match std::fs::read(path) {
        Ok(data) => match serde_json::from_slice::<Config>(&data) {
            Ok(config) => (config.normalized(), None),
            Err(error) => (
                Config::default(),
                Some(format!("{}: {error}", path.display())),
            ),
        },
        Err(_) => (Config::default(), None),
    }
}

/// Workspaces opened on Windows before 0.4.1 were kept as `\\?\D:\…`.
/// Gives them their plain path and moves their data (the session tree) to
/// the folder of the new identifier; a workspace known under both forms
/// keeps the plain one. Returns whether anything changed.
pub fn plain_workspace_paths(config: &mut Config, paths: &crate::paths::AppPaths) -> bool {
    let mut changed = false;
    let mut index = 0;
    while index < config.workspaces.len() {
        let old = config.workspaces[index].path.clone();
        let new = plain_path(&old);
        if new == old {
            index += 1;
            continue;
        }
        changed = true;
        let old_dir = paths.workspace_dir(&workspace_id(&old));
        let new_dir = paths.workspace_dir(&workspace_id(&new));
        if old_dir.is_dir() && !new_dir.exists() {
            let _ = std::fs::rename(&old_dir, &new_dir);
        }
        if config.workspaces.iter().any(|known| known.path == new) {
            config.workspaces.remove(index);
        } else {
            config.workspaces[index].path = new;
            index += 1;
        }
    }
    changed
}

pub fn save_config(path: &Path, config: &Config) -> std::io::Result<()> {
    let data = serde_json::to_vec_pretty(config).map_err(std::io::Error::other)?;
    write_atomic(path, &data)
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct SessionFile {
    #[serde(default)]
    tree: Vec<Session>,
    /// Names of conversations removed from the tree, by Claude session ID.
    #[serde(default)]
    hidden_names: HashMap<String, String>,
}

/// Saves the JSON document of a session tree.
pub type SaveTree = Box<dyn Fn(&[u8]) -> std::io::Result<()> + Send + Sync>;

/// Where a session tree is kept.
pub enum Persist {
    File(PathBuf),
    /// Elsewhere, for example by the agent of a remote workspace.
    With(SaveTree),
}

/// The session tree of one workspace, saved after every change.
pub struct SessionStore {
    persist: Persist,
    data: Mutex<SessionFile>,
}

impl SessionStore {
    pub fn open(workspace_dir: &Path) -> Self {
        let path = workspace_dir.join("sessions.json");
        let data = std::fs::read(&path)
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default();
        Self {
            persist: Persist::File(path),
            data: Mutex::new(data),
        }
    }

    /// A tree from its JSON document (empty for a new one), saved by `persist`.
    pub fn from_document(document: &str, persist: Persist) -> Self {
        Self {
            persist,
            data: Mutex::new(serde_json::from_str(document).unwrap_or_default()),
        }
    }

    /// Takes over a tree changed elsewhere; returns whether it differs.
    pub fn replace_document(&self, document: &str) -> bool {
        let Ok(new) = serde_json::from_str::<SessionFile>(document) else {
            return false;
        };
        let mut data = self.data.lock().expect("session store poisoned");
        let changed = data.tree != new.tree || data.hidden_names != new.hidden_names;
        *data = new;
        changed
    }

    fn update<T>(&self, change: impl FnOnce(&mut SessionFile) -> T) -> std::io::Result<T> {
        let mut data = self.data.lock().expect("session store poisoned");
        let result = change(&mut data);
        let bytes = serde_json::to_vec_pretty(&*data).map_err(std::io::Error::other)?;
        match &self.persist {
            Persist::File(path) => write_atomic(path, &bytes)?,
            Persist::With(save) => save(&bytes)?,
        }
        Ok(result)
    }

    pub fn tree(&self) -> Vec<Session> {
        self.data
            .lock()
            .expect("session store poisoned")
            .tree
            .clone()
    }

    pub fn find(&self, key: &str) -> Option<Session> {
        self.data
            .lock()
            .expect("session store poisoned")
            .tree
            .iter()
            .find(|item| item.key == key)
            .cloned()
    }

    pub fn add(&self, session: Session) -> std::io::Result<Session> {
        self.update(|data| {
            data.hidden_names.remove(&session.claude_id);
            data.tree.push(session.clone());
            session
        })
    }

    pub fn rename(&self, key: &str, name: &str) -> std::io::Result<()> {
        let name = name.trim();
        self.update(|data| {
            if let Some(item) = data.tree.iter_mut().find(|item| item.key == key) {
                item.name = if name.is_empty() {
                    DEFAULT_NAME.to_owned()
                } else {
                    name.to_owned()
                };
                item.renamed = !name.is_empty();
            }
        })
    }

    /// Takes a title Claude Code gave the conversation, unless the user
    /// renamed the item. Returns whether the name changed.
    pub fn set_title(&self, key: &str, title: &str) -> std::io::Result<bool> {
        if title.is_empty() {
            return Ok(false);
        }
        {
            let data = self.data.lock().expect("session store poisoned");
            let unchanged = data
                .tree
                .iter()
                .find(|item| item.key == key)
                .is_none_or(|item| item.renamed || item.name == title);
            if unchanged {
                return Ok(false);
            }
        }
        self.update(|data| {
            if let Some(item) = data.tree.iter_mut().find(|item| item.key == key) {
                item.name = title.to_owned();
            }
            true
        })
    }

    pub fn set_claude_id(&self, key: &str, claude_id: &str) -> std::io::Result<()> {
        self.update(|data| {
            if let Some(item) = data.tree.iter_mut().find(|item| item.key == key) {
                item.claude_id = claude_id.to_owned();
            }
        })
    }

    /// Puts the items in the given order; unknown keys are ignored and
    /// missing items keep their place at the end.
    pub fn reorder(&self, keys: &[String]) -> std::io::Result<()> {
        self.update(|data| {
            let mut ordered = Vec::with_capacity(data.tree.len());
            for key in keys {
                if let Some(index) = data.tree.iter().position(|item| &item.key == key) {
                    ordered.push(data.tree.remove(index));
                }
            }
            ordered.append(&mut data.tree);
            data.tree = ordered;
        })
    }

    /// Removes an item from the tree and remembers its name for the list of
    /// hidden sessions.
    pub fn remove(&self, key: &str) -> std::io::Result<()> {
        self.update(|data| {
            if let Some(index) = data.tree.iter().position(|item| item.key == key) {
                let item = data.tree.remove(index);
                data.hidden_names.insert(item.claude_id, item.name);
            }
        })
    }

    pub fn hidden_name(&self, claude_id: &str) -> Option<String> {
        self.data
            .lock()
            .expect("session store poisoned")
            .hidden_names
            .get(claude_id)
            .cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(key: &str) -> Session {
        Session {
            key: key.into(),
            claude_id: format!("c-{key}"),
            name: DEFAULT_NAME.into(),
            renamed: false,
        }
    }

    #[test]
    fn tree_survives_reopening_in_order() {
        let dir = tempdir();
        let store = SessionStore::open(&dir);
        for key in ["a", "b", "c"] {
            store.add(session(key)).unwrap();
        }
        store.reorder(&["c".into(), "a".into()]).unwrap();
        store.rename("a", "Fix login").unwrap();
        store.remove("b").unwrap();
        let reopened = SessionStore::open(&dir);
        let keys: Vec<String> = reopened.tree().into_iter().map(|item| item.key).collect();
        assert_eq!(keys, ["c", "a"]);
        assert!(reopened.find("a").unwrap().renamed);
        assert_eq!(reopened.hidden_name("c-b").as_deref(), Some(DEFAULT_NAME));
    }

    #[test]
    fn titles_do_not_override_user_names() {
        let dir = tempdir();
        let store = SessionStore::open(&dir);
        store.add(session("a")).unwrap();
        assert!(store.set_title("a", "From transcript").unwrap());
        assert!(!store.set_title("a", "From transcript").unwrap());
        store.rename("a", "Mine").unwrap();
        assert!(!store.set_title("a", "Other").unwrap());
        assert_eq!(store.find("a").unwrap().name, "Mine");
    }

    #[test]
    fn older_configs_keep_their_update_server() {
        let with_server: Config =
            serde_json::from_str(r#"{"update_server": "http://updates.example.invalid:8099/"}"#)
                .unwrap();
        let with_server = with_server.normalized();
        assert_eq!(with_server.update_source, Some(UpdateSource::Server));
        assert_eq!(
            with_server.update_url("https://github.invalid/").as_deref(),
            Some("http://updates.example.invalid:8099/")
        );
        let without: Config = serde_json::from_str(r#"{"update_server": ""}"#).unwrap();
        let without = without.normalized();
        assert_eq!(
            without.update_url("https://github.invalid/").as_deref(),
            Some("https://github.invalid/")
        );
        let off = Config {
            update_source: Some(UpdateSource::Off),
            ..Config::default()
        };
        assert_eq!(off.update_url("https://github.invalid/"), None);
    }

    #[test]
    fn config_is_normalized() {
        let config = Config {
            command: "  ".into(),
            font_size: 99,
            scroll_speed: 0.0,
            ..Config::default()
        }
        .normalized();
        assert_eq!(config.command, DEFAULT_COMMAND);
        assert_eq!(config.font_size, MAX_FONT_SIZE);
        assert_eq!(config.scroll_speed, MIN_SCROLL_SPEED);
    }

    #[test]
    fn verbatim_windows_paths_become_plain_with_their_sessions() {
        let root = tempdir();
        let paths = crate::paths::AppPaths::at(&root);
        let known = |path: &str| KnownWorkspace {
            path: path.into(),
            ..Default::default()
        };
        let mut config = Config {
            workspaces: vec![
                known(r"\\?\D:\dev2"),
                known(r"\\?\E:\both"),
                known(r"E:\both"),
                known("/home/me/ws"),
            ],
            ..Default::default()
        };
        let old = SessionStore::open(&paths.workspace_dir(&workspace_id(r"\\?\D:\dev2")));
        old.add(session("a")).unwrap();

        assert!(plain_workspace_paths(&mut config, &paths));
        let kept: Vec<&str> = config
            .workspaces
            .iter()
            .map(|known| known.path.as_str())
            .collect();
        assert_eq!(kept, [r"D:\dev2", r"E:\both", "/home/me/ws"]);
        let moved = SessionStore::open(&paths.workspace_dir(&workspace_id(r"D:\dev2")));
        assert_eq!(moved.tree().len(), 1);
        assert!(!plain_workspace_paths(&mut config, &paths));
        let _ = std::fs::remove_dir_all(root);
    }

    pub(crate) fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("repohive-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
