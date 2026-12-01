//! Sessions of the tree and their state.

use serde::{Deserialize, Serialize};

pub const DEFAULT_NAME: &str = "New session";

/// One item of the session tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    /// Identity of the tree item; stays when Claude Code switches to another
    /// conversation (`/clear`).
    pub key: String,
    /// The Claude Code session ID the item resumes.
    pub claude_id: String,
    pub name: String,
    /// Set once the user renamed the item; titles from the transcript are
    /// then ignored.
    #[serde(default)]
    pub renamed: bool,
}

/// What a session is doing. Shown with a shape and text, not only a color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum Status {
    #[default]
    NotStarted,
    /// Claude Code waits for the user (a permission, a question).
    NeedsInput,
    /// Idle at the prompt.
    Idle,
    Working,
    /// Finished a turn while the user was looking at another session.
    DoneInBackground,
    Exited(i32),
}

impl Status {
    pub fn is_running(self) -> bool {
        !matches!(self, Status::NotStarted | Status::Exited(_))
    }

    /// A stable name used by the user interface.
    pub fn code(self) -> &'static str {
        match self {
            Status::NotStarted => "not-started",
            Status::NeedsInput => "needs-input",
            Status::Idle => "idle",
            Status::Working => "working",
            Status::DoneInBackground => "done",
            Status::Exited(_) => "exited",
        }
    }
}

/// What a running session reports through its status line.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SessionInfo {
    pub model: String,
    pub effort: String,
    /// False until the model answered for the first time.
    pub context_known: bool,
    pub context_percent: f64,
    pub context_size: u64,
    pub cost_usd: f64,
}

/// Shortens a text to a number of characters, adding an ellipsis.
pub fn truncate(text: &str, limit: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

pub fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}
