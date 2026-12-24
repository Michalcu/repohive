//! How `connect`, the hooks and the daemon reach each other on one computer.
//!
//! On Unix it is a socket file in the agent's private folder; the daemon
//! also checks that the other end is the same user. Windows has no such
//! socket in Rust's standard library, so there the daemon listens on a TCP
//! port of 127.0.0.1 and writes the port and two random tokens into the
//! private folder: a client proves itself with the first token, the daemon
//! with the second (so a port taken over after the daemon ended gets nothing
//! from a client).

use std::io;

use crate::paths::AgentPaths;

#[cfg(unix)]
pub type Stream = std::os::unix::net::UnixStream;
#[cfg(windows)]
pub type Stream = std::net::TcpStream;

#[cfg(unix)]
mod platform {
    use std::fs;
    use std::io;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};

    use anyhow::Context;

    use crate::paths::{AgentPaths, uid};

    pub struct Listener(UnixListener);

    pub fn connect(paths: &AgentPaths) -> io::Result<UnixStream> {
        UnixStream::connect(&paths.socket)
    }

    pub fn listen(paths: &AgentPaths) -> anyhow::Result<Listener> {
        let _ = fs::remove_file(&paths.socket);
        let listener = UnixListener::bind(&paths.socket)
            .with_context(|| format!("could not listen on {}", paths.socket.display()))?;
        fs::set_permissions(&paths.socket, fs::Permissions::from_mode(0o600))?;
        Ok(Listener(listener))
    }

    impl Listener {
        pub fn accept(&self) -> io::Result<UnixStream> {
            self.0.accept().map(|(stream, _)| stream)
        }
    }

    /// Whether the other end is the same user.
    pub fn authorize(stream: &UnixStream) -> bool {
        peer_uid(stream) == Some(uid())
    }

    #[cfg(target_os = "linux")]
    fn peer_uid(stream: &UnixStream) -> Option<u32> {
        let mut credentials = libc::ucred {
            pid: 0,
            uid: u32::MAX,
            gid: 0,
        };
        let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: the buffer and its length describe a valid ucred structure.
        let result = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut credentials as *mut libc::ucred).cast(),
                &mut length,
            )
        };
        (result == 0).then_some(credentials.uid)
    }

    #[cfg(not(target_os = "linux"))]
    fn peer_uid(stream: &UnixStream) -> Option<u32> {
        let mut uid = u32::MAX;
        let mut gid = 0;
        // SAFETY: both pointers are valid for writing.
        let result = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
        (result == 0).then_some(uid)
    }
}

#[cfg(windows)]
mod platform {
    use std::io::{self, Read, Write};
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::time::Duration;

    use anyhow::Context;

    use crate::paths::{AgentPaths, write_private};

    /// How long a new connection may take to prove itself.
    const PROOF_TIMEOUT: Duration = Duration::from_secs(5);

    pub struct Listener {
        listener: TcpListener,
        client_token: String,
        agent_token: String,
    }

    /// What the daemon wrote: port, the client's token, the daemon's token.
    struct Address {
        port: u16,
        client_token: String,
        agent_token: String,
    }

    fn token() -> String {
        format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        )
    }

    fn read_address(paths: &AgentPaths) -> io::Result<Address> {
        let text = std::fs::read_to_string(&paths.socket)?;
        let words: Vec<&str> = text.split_whitespace().collect();
        match words.as_slice() {
            [port, client, agent] => Ok(Address {
                port: port.parse().map_err(io::Error::other)?,
                client_token: client.to_string(),
                agent_token: agent.to_string(),
            }),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected agent address",
            )),
        }
    }

    /// One line, read a byte at a time so that nothing after it is taken.
    fn read_token(stream: &mut TcpStream) -> io::Result<String> {
        let mut line = Vec::new();
        let mut byte = [0u8; 1];
        while line.len() < 128 {
            if stream.read(&mut byte)? == 0 {
                break;
            }
            if byte[0] == b'\n' {
                return String::from_utf8(line).map_err(io::Error::other);
            }
            line.push(byte[0]);
        }
        Err(io::Error::new(io::ErrorKind::InvalidData, "no token"))
    }

    /// Compares without stopping at the first difference.
    fn same(a: &str, b: &str) -> bool {
        a.len() == b.len()
            && a.bytes()
                .zip(b.bytes())
                .fold(0u8, |diff, (x, y)| diff | (x ^ y))
                == 0
    }

    pub fn connect(paths: &AgentPaths) -> io::Result<TcpStream> {
        let address = read_address(paths)?;
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, address.port))?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(PROOF_TIMEOUT))?;
        stream.write_all(format!("{}\n", address.client_token).as_bytes())?;
        let answer = read_token(&mut stream)?;
        if !same(&answer, &address.agent_token) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the port does not belong to the agent",
            ));
        }
        stream.set_read_timeout(None)?;
        Ok(stream)
    }

    pub fn listen(paths: &AgentPaths) -> anyhow::Result<Listener> {
        let listener =
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).context("could not listen on 127.0.0.1")?;
        let port = listener.local_addr()?.port();
        let (client_token, agent_token) = (token(), token());
        write_private(
            &paths.socket,
            format!("{port} {client_token} {agent_token}\n").as_bytes(),
        )
        .with_context(|| format!("could not write {}", paths.socket.display()))?;
        Ok(Listener {
            listener,
            client_token,
            agent_token,
        })
    }

    impl Listener {
        /// The next connection that proves itself; the proof is read in
        /// the thread that serves it (see `authorize`).
        pub fn accept(&self) -> io::Result<TcpStream> {
            let (stream, _) = self.listener.accept()?;
            stream.set_nodelay(true)?;
            Ok(stream)
        }

        pub fn tokens(&self) -> (String, String) {
            (self.client_token.clone(), self.agent_token.clone())
        }
    }

    /// Reads the client's token and answers with the daemon's.
    pub fn prove(stream: &mut TcpStream, (client, agent): &(String, String)) -> bool {
        let checked = (|| -> io::Result<bool> {
            stream.set_read_timeout(Some(PROOF_TIMEOUT))?;
            let token = read_token(stream)?;
            if !same(&token, client) {
                return Ok(false);
            }
            stream.write_all(format!("{agent}\n").as_bytes())?;
            stream.set_read_timeout(None)?;
            Ok(true)
        })();
        checked.unwrap_or(false)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn tokens_compare_whole() {
            assert!(same("abc", "abc"));
            assert!(!same("abc", "abd"));
            assert!(!same("abc", "ab"));
            assert_eq!(token().len(), 64);
        }
    }
}

pub use platform::Listener;

/// Connects to the running daemon; fails when none runs.
pub fn connect(paths: &AgentPaths) -> io::Result<Stream> {
    platform::connect(paths)
}

/// Starts listening for clients.
pub fn listen(paths: &AgentPaths) -> anyhow::Result<Listener> {
    platform::listen(paths)
}

/// Checks a new connection; a refused one is dropped.
pub struct Gate {
    #[cfg(windows)]
    tokens: (String, String),
}

impl Gate {
    pub fn of(listener: &Listener) -> Self {
        #[cfg(unix)]
        let _ = listener;
        Self {
            #[cfg(windows)]
            tokens: listener.tokens(),
        }
    }

    #[cfg(unix)]
    pub fn admit(&self, stream: &mut Stream) -> bool {
        platform::authorize(stream)
    }

    #[cfg(windows)]
    pub fn admit(&self, stream: &mut Stream) -> bool {
        platform::prove(stream, &self.tokens)
    }
}
