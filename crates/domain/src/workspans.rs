//! When each session was working, to guess which one changed a file that no
//! recorded edit explains.

use std::collections::HashMap;
use std::time::{Duration, SystemTime};

const MAX_SPANS: usize = 500;

/// A file may get its modification time a moment after the session that
/// wrote it reports the end of its turn.
pub const SLACK: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkSpan {
    pub start: SystemTime,
    /// `None` while the session still works.
    pub end: Option<SystemTime>,
}

impl WorkSpan {
    pub fn contains(&self, moment: SystemTime) -> bool {
        if moment < self.start {
            return false;
        }
        match self.end {
            None => true,
            Some(end) => moment <= end + SLACK,
        }
    }
}

#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct WorkLog {
    spans: HashMap<String, Vec<WorkSpan>>,
}

impl WorkLog {
    /// Notes that a session started or stopped working.
    pub fn record(&mut self, key: &str, working: bool, now: SystemTime) {
        let spans = self.spans.entry(key.to_owned()).or_default();
        let open = spans.last().is_some_and(|span| span.end.is_none());
        match (working, open) {
            (true, false) => spans.push(WorkSpan {
                start: now,
                end: None,
            }),
            (false, true) => spans.last_mut().expect("open span").end = Some(now),
            _ => {}
        }
        if spans.len() > MAX_SPANS {
            let excess = spans.len() - MAX_SPANS;
            spans.drain(..excess);
        }
    }

    /// The sessions that were working at a moment, sorted.
    pub fn working_at(&self, moment: SystemTime) -> Vec<String> {
        let mut keys: Vec<String> = self
            .spans
            .iter()
            .filter(|(_, spans)| spans.iter().any(|span| span.contains(moment)))
            .map(|(key, _)| key.clone())
            .collect();
        keys.sort();
        keys
    }

    pub fn forget(&mut self, key: &str) {
        self.spans.remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn span_contains() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let minute = Duration::from_secs(60);
        let second = Duration::from_secs(1);
        let closed = WorkSpan {
            start,
            end: Some(start + minute),
        };
        let open = WorkSpan { start, end: None };
        assert!(!closed.contains(start - second));
        assert!(closed.contains(start + minute / 2));
        assert!(closed.contains(start + minute + SLACK));
        assert!(!closed.contains(start + minute + SLACK + second));
        assert!(open.contains(start + minute * 60));
        assert!(!open.contains(start - second));
    }

    #[test]
    fn log_records_and_finds_sessions() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let mut log = WorkLog::default();
        log.record("b", true, start);
        log.record("a", true, start + Duration::from_secs(10));
        log.record("b", false, start + Duration::from_secs(20));
        assert_eq!(log.working_at(start + Duration::from_secs(15)), ["a", "b"]);
        assert_eq!(log.working_at(start + Duration::from_secs(100)), ["a"]);
        assert!(log.working_at(start - Duration::from_secs(1)).is_empty());
    }
}
