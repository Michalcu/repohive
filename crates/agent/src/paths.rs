//! Where the agent keeps its socket, lock and log.
//!
//! The folder is private to the user (0700, owned by them); anything else is
//! refused, because the socket gives control over the user's terminals.

use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};

/// Unix socket paths are limited to 108 bytes including the final zero.
const MAX_SOCKET_PATH: usize = 100;

pub struct AgentPaths {
    pub dir: PathBuf,
    pub socket: PathBuf,
    pub lock: PathBuf,
    pub log: PathBuf,
}

impl AgentPaths {
    /// The state folder of this computer: `~/.local/state/repohive-agent/<host>`
    /// (the host name keeps computers apart when the home folder is shared
    /// over the network). A folder under /tmp is used when that path is too
    /// long for a socket.
    pub fn resolve() -> anyhow::Result<Self> {
        let state = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| home().map(|home| home.join(".local/state")))
            .context("the home folder is unknown")?;
        let host = safe_name(&crate::host::hostname());
        let mut dir = state.join("repohive-agent").join(&host);
        if dir.join("agent.sock").as_os_str().len() > MAX_SOCKET_PATH {
            dir = PathBuf::from(format!("/tmp/repohive-agent-{}", uid())).join(&host);
        }
        Ok(Self {
            socket: dir.join("agent.sock"),
            lock: dir.join("agent.lock"),
            log: dir.join("agent.log"),
            dir,
        })
    }

    /// Creates the folder (private to the user) or checks that it is.
    pub fn prepare(&self) -> anyhow::Result<()> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)
            .with_context(|| format!("could not create {}", self.dir.display()))?;
        if let Some(parent) = self.dir.parent() {
            check_private(parent)?;
        }
        check_private(&self.dir)
    }
}

/// Refuses a folder that another user owns or could write to.
pub fn check_private(dir: &Path) -> anyhow::Result<()> {
    let metadata =
        fs::symlink_metadata(dir).with_context(|| format!("could not read {}", dir.display()))?;
    if !metadata.is_dir() {
        bail!("{} is not a folder", dir.display());
    }
    if metadata.uid() != uid() {
        bail!("{} belongs to another user", dir.display());
    }
    if metadata.mode() & 0o077 != 0 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("could not make {} private", dir.display()))?;
    }
    Ok(())
}

pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

pub fn uid() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

/// Letters, digits, `-`, `_` and `.`; anything else becomes `_`.
fn safe_name(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    match name.trim_matches('.') {
        "" => "host".to_owned(),
        _ => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_names_are_safe_in_paths() {
        assert_eq!(safe_name("build-01.example.com"), "build-01.example.com");
        assert_eq!(safe_name("../../etc"), ".._.._etc");
        assert_eq!(safe_name(".."), "host");
        assert_eq!(safe_name(""), "host");
    }

    #[test]
    fn refuses_folders_others_can_write() {
        let dir = std::env::temp_dir().join(format!("rh-agent-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o777)).unwrap();
        check_private(&dir).unwrap();
        let mode = fs::metadata(&dir).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o700);
        assert!(check_private(Path::new("/")).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }
}
