//! What sessions are doing, from the hooks and status lines of Claude Code.
//!
//! The same tracker runs in the window of a local workspace and in the agent
//! of a remote one, so that a session keeps its state while no window shows
//! it. "Finished in background" is not stored: a session finished in the
//! background when it went to rest after it was last seen.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::session::{SessionInfo, Status};
use crate::workspans::WorkLog;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionState {
    /// Never `DoneInBackground`; see [`SessionState::shown_status`].
    pub status: Status,
    pub info: SessionInfo,
    /// When the session last stopped working (milliseconds since 1970).
    pub finished_at: i64,
    /// When a user last looked at the session.
    pub seen_at: i64,
    /// When the status last changed (milliseconds since 1970); 0 when not
    /// known (states from agents before 0.2.5).
    #[serde(default)]
    pub changed_at: i64,
}

impl SessionState {
    /// The status to show: a session at rest that finished after it was
    /// last seen finished in the background.
    pub fn shown_status(&self) -> Status {
        if self.status == Status::Idle && self.finished_at > self.seen_at {
            Status::DoneInBackground
        } else {
            self.status
        }
    }
}

/// A hook call, as far as the state cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookKind {
    /// A prompt was submitted or a tool runs.
    Working,
    /// The turn ended, or Claude Code waits idle at the prompt.
    AtRest,
    /// A permission prompt or question waits for the user.
    NeedsInput,
}

impl HookKind {
    /// The kind of a hook event of Claude Code; `None` for events that do not
    /// change the state.
    pub fn of(event_name: &str, notification_type: &str) -> Option<Self> {
        match event_name {
            "UserPromptSubmit" | "PreToolUse" | "PostToolUse" => Some(HookKind::Working),
            "Stop" => Some(HookKind::AtRest),
            "Notification" => match notification_type {
                "idle_prompt" => Some(HookKind::AtRest),
                "permission_prompt" | "elicitation_dialog" | "agent_needs_input" => {
                    Some(HookKind::NeedsInput)
                }
                _ => None,
            },
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Tracker {
    states: HashMap<String, SessionState>,
    work_log: WorkLog,
}

pub fn millis(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl Tracker {
    pub fn state(&self, key: &str) -> SessionState {
        self.states.get(key).cloned().unwrap_or_default()
    }

    pub fn status(&self, key: &str) -> Status {
        self.states.get(key).map(|s| s.status).unwrap_or_default()
    }

    pub fn work_log(&self) -> &WorkLog {
        &self.work_log
    }

    /// Takes over a state reported by an agent.
    pub fn set_state(&mut self, key: &str, state: SessionState) {
        self.states.insert(key.to_owned(), state);
    }

    pub fn started(&mut self, key: &str, now: SystemTime) {
        let state = self.states.entry(key.to_owned()).or_default();
        state.status = Status::Idle;
        state.changed_at = millis(now);
    }

    pub fn exited(&mut self, key: &str, code: i32, now: SystemTime) {
        let state = self.states.entry(key.to_owned()).or_default();
        state.status = Status::Exited(code);
        state.changed_at = millis(now);
        self.work_log.record(key, false, now);
    }

    /// Applies a hook; returns the state before and after when it changed.
    /// Sessions that are not running ignore hooks.
    pub fn hook(
        &mut self,
        key: &str,
        kind: HookKind,
        now: SystemTime,
    ) -> Option<(SessionState, SessionState)> {
        let state = self.states.get_mut(key)?;
        if !state.status.is_running() {
            return None;
        }
        let before = state.clone();
        let next = match kind {
            HookKind::Working => Status::Working,
            HookKind::AtRest => Status::Idle,
            HookKind::NeedsInput => Status::NeedsInput,
        };
        if next == state.status {
            return None;
        }
        if state.status == Status::Working && next != Status::Working {
            state.finished_at = millis(now);
        }
        state.status = next;
        state.changed_at = millis(now);
        let after = state.clone();
        self.work_log.record(key, next == Status::Working, now);
        Some((before, after))
    }

    /// Records what the status line reports; returns whether it changed.
    pub fn info(&mut self, key: &str, info: SessionInfo) -> bool {
        let state = self.states.entry(key.to_owned()).or_default();
        if state.info == info {
            return false;
        }
        state.info = info;
        true
    }

    /// A user looks at the session now; returns whether that changes what
    /// is shown.
    pub fn seen(&mut self, key: &str, now: SystemTime) -> bool {
        let Some(state) = self.states.get_mut(key) else {
            return false;
        };
        let before = state.shown_status();
        state.seen_at = millis(now).max(state.finished_at);
        before != state.shown_status()
    }

    pub fn forget(&mut self, key: &str) {
        self.states.remove(key);
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.states.keys()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_800_000_000 + seconds)
    }

    #[test]
    fn hooks_drive_the_status() {
        let mut tracker = Tracker::default();
        assert!(
            tracker.hook("a", HookKind::Working, at(0)).is_none(),
            "not started"
        );
        tracker.started("a", UNIX_EPOCH);
        let (before, after) = tracker.hook("a", HookKind::Working, at(1)).unwrap();
        assert_eq!(
            (before.status, after.status),
            (Status::Idle, Status::Working)
        );
        assert!(
            tracker.hook("a", HookKind::Working, at(2)).is_none(),
            "no change"
        );
        let (_, after) = tracker.hook("a", HookKind::NeedsInput, at(3)).unwrap();
        assert_eq!(after.status, Status::NeedsInput);
        tracker.hook("a", HookKind::Working, at(4)).unwrap();
        tracker.exited("a", 0, at(5));
        assert!(
            tracker.hook("a", HookKind::Working, at(6)).is_none(),
            "exited"
        );
        assert_eq!(tracker.status("a"), Status::Exited(0));
    }

    #[test]
    fn finished_in_background_until_seen() {
        let mut tracker = Tracker::default();
        tracker.started("a", UNIX_EPOCH);
        tracker.seen("a", at(0));
        tracker.hook("a", HookKind::Working, at(1));
        let (_, after) = tracker.hook("a", HookKind::AtRest, at(5)).unwrap();
        assert_eq!(after.shown_status(), Status::DoneInBackground);
        assert!(tracker.seen("a", at(6)));
        assert_eq!(tracker.state("a").shown_status(), Status::Idle);
        assert!(!tracker.seen("a", at(7)), "nothing new to see");

        // Watched while it finishes: idle right away.
        tracker.hook("a", HookKind::Working, at(8));
        tracker.hook("a", HookKind::AtRest, at(9));
        tracker.seen("a", at(9));
        assert_eq!(tracker.state("a").shown_status(), Status::Idle);
    }

    #[test]
    fn hook_kinds() {
        assert_eq!(HookKind::of("PreToolUse", ""), Some(HookKind::Working));
        assert_eq!(HookKind::of("Stop", ""), Some(HookKind::AtRest));
        assert_eq!(
            HookKind::of("Notification", "permission_prompt"),
            Some(HookKind::NeedsInput)
        );
        assert_eq!(
            HookKind::of("Notification", "idle_prompt"),
            Some(HookKind::AtRest)
        );
        assert_eq!(HookKind::of("Notification", "other"), None);
        assert_eq!(HookKind::of("SessionStart", ""), None);
    }

    #[test]
    fn work_spans_follow_hooks() {
        let mut tracker = Tracker::default();
        tracker.started("a", UNIX_EPOCH);
        tracker.hook("a", HookKind::Working, at(10));
        tracker.hook("a", HookKind::AtRest, at(20));
        assert_eq!(tracker.work_log().working_at(at(15)), ["a"]);
        assert!(tracker.work_log().working_at(at(40)).is_empty());
    }
}
