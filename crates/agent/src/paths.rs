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

/// Writes a file of the agent's own data: folders 0700, the file 0600,
/// replaced atomically. Existing folders and files are made private too.
pub fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other("no folder"))?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other("no file name"))?;
    let temporary = dir.join(format!(".{}.tmp", name.to_string_lossy()));
    let mut file = fs::File::options()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(data)?;
    file.sync_all()?;
    fs::rename(&temporary, path)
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
    fn private_files_are_private() {
        let root = std::env::temp_dir().join(format!("rh-private-{}", std::process::id()));
        let file = root.join("a/b/data.json");
        write_private(&file, b"one").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        write_private(&file, b"two").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"two");
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o600);
        assert_eq!(
            fs::metadata(root.join("a/b")).unwrap().mode() & 0o777,
            0o700
        );
        fs::remove_dir_all(&root).unwrap();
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
