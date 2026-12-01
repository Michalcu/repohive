//! The protocol between RepoHive and `repohive-agent` on another computer.
//!
//! The agent's `connect` command prints one handshake line, then both sides
//! exchange frames: `u32 length (big endian) | u8 kind | payload`. Control
//! messages are JSON; terminal data and screen snapshots are binary.
//!
//! Anything before the handshake line is skipped: shell start-up files on
//! the server may print banners.

use std::io::{self, BufRead, Read, Write};

mod messages;

pub use messages::*;

/// The version of the messages; the handshake carries the range an agent
/// understands.
pub const PROTOCOL_VERSION: u32 = 1;

/// The start of the handshake line.
pub const MAGIC: &str = "REPOHIVE-AGENT";

/// The largest frame either side accepts.
pub const MAX_FRAME: usize = 16 * 1024 * 1024;

/// How much text before the handshake line is skipped before giving up.
pub const MAX_PREAMBLE: usize = 64 * 1024;

const KIND_CONTROL: u8 = 0;
const KIND_OUTPUT: u8 = 1;
const KIND_SNAPSHOT: u8 = 2;
const KIND_INPUT: u8 = 3;

/// One unit on the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// A JSON message: [`ClientMessage`] or [`AgentMessage`].
    Control(Vec<u8>),
    /// Output of a terminal, in the order the program wrote it.
    Output { channel: u32, data: Vec<u8> },
    /// The state of a terminal's screen; the output that follows continues
    /// from it.
    Snapshot { channel: u32, data: Vec<u8> },
    /// Keys and pasted text for a terminal.
    Input { channel: u32, data: Vec<u8> },
}

impl Frame {
    pub fn control<T: serde::Serialize>(message: &T) -> Self {
        Frame::Control(serde_json::to_vec(message).expect("messages serialize"))
    }

    pub fn parse_control<T: serde::de::DeserializeOwned>(data: &[u8]) -> io::Result<T> {
        serde_json::from_slice(data).map_err(|error| invalid(format!("bad message: {error}")))
    }
}

pub fn write_frame(writer: &mut impl Write, frame: &Frame) -> io::Result<()> {
    let (kind, channel, data) = match frame {
        Frame::Control(data) => (KIND_CONTROL, None, data),
        Frame::Output { channel, data } => (KIND_OUTPUT, Some(*channel), data),
        Frame::Snapshot { channel, data } => (KIND_SNAPSHOT, Some(*channel), data),
        Frame::Input { channel, data } => (KIND_INPUT, Some(*channel), data),
    };
    let length = 1 + channel.map_or(0, |_| 4) + data.len();
    if length > MAX_FRAME {
        return Err(invalid(format!("frame of {length} bytes is too large")));
    }
    let mut header = Vec::with_capacity(9);
    header.extend_from_slice(&(length as u32).to_be_bytes());
    header.push(kind);
    if let Some(channel) = channel {
        header.extend_from_slice(&channel.to_be_bytes());
    }
    writer.write_all(&header)?;
    writer.write_all(data)?;
    Ok(())
}

/// The next frame; `None` at a clean end of the stream.
pub fn read_frame(reader: &mut impl Read) -> io::Result<Option<Frame>> {
    let mut length = [0u8; 4];
    match reader.read_exact(&mut length) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    let length = u32::from_be_bytes(length) as usize;
    if length == 0 || length > MAX_FRAME {
        return Err(invalid(format!("frame length {length} is out of range")));
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    let kind = body[0];
    let channel_and_data = |body: &[u8]| -> io::Result<(u32, Vec<u8>)> {
        let channel = body
            .get(1..5)
            .ok_or_else(|| invalid("frame without a channel".into()))?;
        let channel = u32::from_be_bytes(channel.try_into().expect("four bytes"));
        Ok((channel, body[5..].to_vec()))
    };
    let frame = match kind {
        KIND_CONTROL => Frame::Control(body[1..].to_vec()),
        KIND_OUTPUT => {
            let (channel, data) = channel_and_data(&body)?;
            Frame::Output { channel, data }
        }
        KIND_SNAPSHOT => {
            let (channel, data) = channel_and_data(&body)?;
            Frame::Snapshot { channel, data }
        }
        KIND_INPUT => {
            let (channel, data) = channel_and_data(&body)?;
            Frame::Input { channel, data }
        }
        other => return Err(invalid(format!("unknown frame kind {other}"))),
    };
    Ok(Some(frame))
}

/// What the agent announces before the frames start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handshake {
    /// Echo of the client's random value, so that a banner cannot pass for
    /// the handshake.
    pub nonce: String,
    pub agent_version: String,
    pub min_protocol: u32,
    pub max_protocol: u32,
}

impl Handshake {
    pub fn line(&self) -> String {
        format!(
            "{MAGIC} {} {} {} {}\n",
            self.nonce, self.agent_version, self.min_protocol, self.max_protocol
        )
    }

    fn parse(line: &str) -> Option<Self> {
        let mut words = line.split_ascii_whitespace();
        if words.next()? != MAGIC {
            return None;
        }
        let handshake = Handshake {
            nonce: words.next()?.to_owned(),
            agent_version: words.next()?.to_owned(),
            min_protocol: words.next()?.parse().ok()?,
            max_protocol: words.next()?.parse().ok()?,
        };
        words.next().is_none().then_some(handshake)
    }

    pub fn supports(&self, version: u32) -> bool {
        (self.min_protocol..=self.max_protocol).contains(&version)
    }
}

/// Skips whatever the server printed first and returns the handshake that
/// carries `nonce`. The skipped text is returned too, for error messages.
pub fn read_handshake(reader: &mut impl BufRead, nonce: &str) -> io::Result<(Handshake, String)> {
    let mut skipped = String::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = reader
            .by_ref()
            .take((MAX_PREAMBLE - skipped.len().min(MAX_PREAMBLE)) as u64 + 1)
            .read_until(b'\n', &mut line)?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("the agent ended before its handshake: {}", skipped.trim()),
            ));
        }
        let text = String::from_utf8_lossy(&line);
        if let Some(handshake) = Handshake::parse(text.trim_end())
            && handshake.nonce == nonce
        {
            return Ok((handshake, skipped));
        }
        skipped.push_str(&text);
        if skipped.len() > MAX_PREAMBLE {
            return Err(invalid("no handshake from the agent".into()));
        }
    }
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        let frames = [
            Frame::Control(br#"{"a":1}"#.to_vec()),
            Frame::Output {
                channel: 7,
                data: b"\x1b[31mred".to_vec(),
            },
            Frame::Snapshot {
                channel: 1,
                data: vec![0; 1000],
            },
            Frame::Input {
                channel: u32::MAX,
                data: Vec::new(),
            },
        ];
        let mut wire = Vec::new();
        for frame in &frames {
            write_frame(&mut wire, frame).unwrap();
        }
        let mut reader = wire.as_slice();
        for frame in &frames {
            assert_eq!(read_frame(&mut reader).unwrap().as_ref(), Some(frame));
        }
        assert_eq!(read_frame(&mut reader).unwrap(), None);
    }

    #[test]
    fn rejects_bad_frames() {
        let too_long = (MAX_FRAME as u32 + 1).to_be_bytes();
        assert!(read_frame(&mut too_long.as_slice()).is_err());
        let empty = 0u32.to_be_bytes();
        assert!(read_frame(&mut empty.as_slice()).is_err());
        let unknown = [0, 0, 0, 1, 99];
        assert!(read_frame(&mut unknown.as_slice()).is_err());
        let no_channel = [0, 0, 0, 2, KIND_OUTPUT, 1];
        assert!(read_frame(&mut no_channel.as_slice()).is_err());
        let truncated = [0, 0, 0, 10, KIND_CONTROL, b'{'];
        assert!(read_frame(&mut truncated.as_slice()).is_err());
        let big = Frame::Control(vec![b' '; MAX_FRAME]);
        assert!(write_frame(&mut Vec::new(), &big).is_err());
    }

    #[test]
    fn handshake_skips_banners_and_foreign_nonces() {
        let handshake = Handshake {
            nonce: "abc123".into(),
            agent_version: "0.2.0".into(),
            min_protocol: 1,
            max_protocol: 1,
        };
        let forged = Handshake {
            nonce: "other".into(),
            ..handshake.clone()
        };
        let stream = format!(
            "Welcome to the server\n{}{}rest",
            forged.line(),
            handshake.line()
        );
        let mut reader = io::BufReader::new(stream.as_bytes());
        let (found, skipped) = read_handshake(&mut reader, "abc123").unwrap();
        assert_eq!(found, handshake);
        assert!(skipped.starts_with("Welcome"));
        let mut rest = String::new();
        reader.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "rest");
        assert!(found.supports(1) && !found.supports(2));
    }

    #[test]
    fn handshake_gives_up_on_endless_text() {
        let stream = "x".repeat(MAX_PREAMBLE * 2);
        let mut reader = io::BufReader::new(stream.as_bytes());
        assert!(read_handshake(&mut reader, "n").is_err());
        let mut empty = io::BufReader::new(&b"banner only\n"[..]);
        assert!(read_handshake(&mut empty, "n").is_err());
    }
}
