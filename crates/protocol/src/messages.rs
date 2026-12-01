//! Control messages. Requests carry an ID that their response repeats;
//! events come unasked.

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
    /// Starts a terminal unless one with the key runs already.
    Start(StartTerminal),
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
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StartTerminal {
    pub key: String,
    /// The command in the syntax of the user's login shell.
    pub command: String,
    /// Arguments passed as separate words.
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub dir: String,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Done,
    Hello(HostInfo),
    Dir(DirListing),
    Attached { channel: u32 },
    Terminals { terminals: Vec<TerminalInfo> },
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Frame;

    #[test]
    fn messages_round_trip_through_frames() {
        let message = ClientMessage::Request {
            id: 3,
            request: Request::Start(StartTerminal {
                key: "k".into(),
                command: "claude".into(),
                args: vec!["--resume".into(), "x y".into()],
                env: vec![("A".into(), "1".into())],
                dir: "/srv/a b".into(),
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
}
