//! Control messages. Requests carry an ID that their response repeats;
//! events come unasked.

use domain::git::FileChange;
use domain::tracker::SessionState;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    Request { id: u64, request: Request },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentMessage {
    Response {
        id: u64,
        result: Result<Response, String>,
    },
    Event {
        event: Event,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    /// Facts about the computer; the first request of a connection.
    Hello,
    /// Subfolders of a folder, for choosing a workspace.
    ListDir {
        path: String,
    },
    /// Sends the terminal's screen and then its output on a channel.
    Attach {
        key: String,
    },
    /// Stops sending a terminal's output; the terminal keeps running.
    Detach {
        channel: u32,
    },
    Resize {
        channel: u32,
        cols: u16,
        rows: u16,
    },
    /// Ends the process of a terminal.
    Kill {
        key: String,
    },
    /// Terminals the agent runs.
    ListTerminals,
    /// Ends the agent and every terminal it runs.
    Shutdown,

    /// Opens a workspace (a folder) and sends its events to this client from
    /// now on.
    OpenWorkspace {
        path: String,
    },
    /// Replaces the session tree (the JSON document of the tree); other
    /// clients that show the workspace get it as an event.
    SaveTree {
        workspace: String,
        tree: String,
    },
    /// Starts Claude Code for a session, resuming its conversation when one
    /// exists.
    StartSession(StartSession),
    /// Starts one of the workspace's shells (the user's login shell in the
    /// workspace folder), unless it runs already. Its terminal has the key
    /// [`shell_key`].
    StartShell {
        workspace: String,
        shell: u32,
        cols: u16,
        rows: u16,
    },
    /// The user looks at a session now.
    Seen {
        workspace: String,
        key: String,
    },
    /// Ends a session's terminal and forgets its state.
    RemoveSession {
        workspace: String,
        key: String,
    },
    /// The git overview of the workspace.
    Overview(OverviewQuery),
    /// The diff of a changed file.
    Diff {
        repo: String,
        change: FileChange,
        has_head: bool,
    },
    /// Recent commits of a branch (`None` for HEAD).
    Log {
        repo: String,
        branch: Option<String>,
        has_upstream: bool,
    },
    Branches {
        repo: String,
    },
    /// Conversations of the workspace, newest first.
    Transcripts {
        workspace: String,
    },
    /// The title Claude Code gave a conversation.
    Title {
        workspace: String,
        claude_id: String,
    },
    /// The plan of a conversation (plan mode), if it has one.
    Plan {
        workspace: String,
        claude_id: String,
    },

    /// An image pasted into a session's terminal: the agent keeps it in its
    /// own folder and answers with the path, which the client then pastes,
    /// so that Claude Code on the server can attach it.
    SaveImage {
        /// PNG, base64-encoded.
        png_base64: String,
    },

    /// A file pasted into a session's terminal, sent in pieces (a frame
    /// holds at most 16 MB and the connection also carries the terminals).
    /// The agent keeps it in the workspace, under `.repohive/pastes`, and
    /// answers `UploadEnd` with its path relative to the workspace. Only a
    /// client that opened the workspace may upload into it. The next prompt
    /// of the session keeps the file if it carries the path, else removes it.
    UploadBegin {
        workspace: String,
        /// The session it is pasted into.
        key: String,
        name: String,
        /// The whole file, in bytes; more data is refused.
        size: u64,
    },
    UploadChunk {
        id: u64,
        data_base64: String,
    },
    UploadEnd {
        id: u64,
    },

    /// From a hook of a session (the agent's `hook` command).
    Hook {
        workspace: String,
        key: String,
        payload: String,
    },
    /// From the status line of a session.
    StatusLine {
        workspace: String,
        key: String,
        payload: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StartSession {
    pub workspace: String,
    pub key: String,
    pub claude_id: String,
    /// The command in the syntax of the user's login shell.
    pub command: String,
    pub extra_args: Vec<String>,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverviewQuery {
    pub workspace: String,
    pub depth: u32,
    pub skip_dirs: Vec<String>,
    pub show_ignored: bool,
    pub ignored_excludes: Vec<String>,
    /// Session key and Claude session ID of every item in the tree.
    pub sessions: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceInfo {
    pub id: String,
    /// The folder with links resolved.
    pub path: String,
    /// The JSON document of the session tree; empty when there is none yet.
    pub tree: String,
    pub sessions: Vec<(String, SessionState)>,
    /// Sessions whose terminal runs.
    pub running: Vec<String>,
    /// Numbers of the workspace's shells that run.
    #[serde(default)]
    pub shells: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptItem {
    pub id: String,
    pub title: String,
    pub first_message: String,
    /// Milliseconds since 1970.
    pub modified: i64,
}

/// The terminal key of one of a workspace's shells.
pub fn shell_key(workspace: &str, shell: u32) -> String {
    format!("shell-{workspace}-{shell}")
}

/// The shell number of a terminal key of the workspace, if it is a shell's.
pub fn shell_of(workspace: &str, key: &str) -> Option<u32> {
    key.strip_prefix(&format!("shell-{workspace}-"))?
        .parse()
        .ok()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Done,
    Hello(HostInfo),
    Dir(DirListing),
    Attached {
        channel: u32,
    },
    Terminals {
        terminals: Vec<TerminalInfo>,
    },
    Workspace(WorkspaceInfo),
    Transcripts {
        items: Vec<TranscriptItem>,
    },
    Title {
        title: String,
    },
    /// A plan file and its Markdown; an empty path when there is no plan.
    Plan {
        path: String,
        text: String,
    },
    Path {
        path: String,
    },
    /// An upload was started (`UploadBegin`).
    Upload {
        id: u64,
    },
    /// A result whose type both sides know from the request: the overview,
    /// a diff, a commit log or branches.
    Json {
        value: serde_json::Value,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostInfo {
    pub agent_version: String,
    pub hostname: String,
    pub home: String,
    pub os: String,
    pub arch: String,
    /// The login manager ends a user's processes at logout, so sessions
    /// would not outlive the connection unless lingering is enabled.
    pub kills_user_processes: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DirListing {
    /// The folder with `~` and `..` resolved.
    pub path: String,
    pub parent: Option<String>,
    pub entries: Vec<DirEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DirEntry {
    pub name: String,
    /// Holds `.git`.
    pub repository: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TerminalInfo {
    pub key: String,
    pub running: bool,
    pub exit_code: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// A terminal's process ended.
    Exited { key: String, code: i32 },
    /// The state of a session changed.
    Session {
        workspace: String,
        key: String,
        state: SessionState,
    },
    /// Another client changed the session tree.
    Tree { workspace: String, tree: String },
    /// A hook call, for what the client does beyond the state: following a
    /// new conversation ID, refreshing after edits, picking up titles.
    Hook {
        workspace: String,
        key: String,
        event_name: String,
        session_id: String,
        agent_id: String,
        tool_name: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Frame;

    #[test]
    fn messages_round_trip_through_frames() {
        let message = ClientMessage::Request {
            id: 3,
            request: Request::StartSession(StartSession {
                workspace: "w".into(),
                key: "k".into(),
                claude_id: "c".into(),
                command: "claude".into(),
                extra_args: vec!["--model".into(), "x y".into()],
                cols: 80,
                rows: 24,
            }),
        };
        let Frame::Control(data) = Frame::control(&message) else {
            unreachable!()
        };
        assert_eq!(
            Frame::parse_control::<ClientMessage>(&data).unwrap(),
            message
        );

        let answer = AgentMessage::Response {
            id: 3,
            result: Err("no such folder".into()),
        };
        let Frame::Control(data) = Frame::control(&answer) else {
            unreachable!()
        };
        assert_eq!(Frame::parse_control::<AgentMessage>(&data).unwrap(), answer);
        assert!(Frame::parse_control::<AgentMessage>(b"{\"type\":\"nope\"}").is_err());
    }

    #[test]
    fn a_full_chunk_fits_in_a_frame() {
        // A chunk of the largest size, base64-encoded, in a control frame.
        let message = ClientMessage::Request {
            id: u64::MAX,
            request: Request::UploadChunk {
                id: u64::MAX,
                data_base64: "A".repeat(4 * 1024 * 1024 / 3 + 4),
            },
        };
        let Frame::Control(data) = Frame::control(&message) else {
            unreachable!()
        };
        assert!(data.len() < crate::MAX_FRAME);
        assert_eq!(
            Frame::parse_control::<ClientMessage>(&data).unwrap(),
            message
        );
    }

    #[test]
    fn shell_keys_round_trip() {
        let key = shell_key("abc123", 7);
        assert_eq!(shell_of("abc123", &key), Some(7));
        assert_eq!(shell_of("other", &key), None);
        assert_eq!(shell_of("abc123", "shell-abc123-x"), None);
        assert_eq!(shell_of("abc123", "0b6c4a1e-9f3d"), None);
    }
}
