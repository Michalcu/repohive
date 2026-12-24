//! Where the agent keeps its socket, lock and log.
//!
//! The folder is private to the user (0700, owned by them); anything else is
//! refused, because the socket gives control over the user's terminals. On
//! Windows it is under `%LOCALAPPDATA%`, which only the user (and the
//! administrators) can open.

use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};

/// Unix socket paths are limited to 108 bytes including the final zero.
#[cfg(unix)]
const MAX_SOCKET_PATH: usize = 100;

pub struct AgentPaths {
    pub dir: PathBuf,
    /// The socket; on Windows the file with the daemon's port (see `ipc`).
    pub socket: PathBuf,
    pub lock: PathBuf,
    pub log: PathBuf,
}

impl AgentPaths {
    /// The state folder of this computer: `~/.local/state/repohive-agent/<host>`
    /// (the host name keeps computers apart when the home folder is shared
    /// over the network). A folder under /tmp is used when that path is too
    /// long for a socket.
    #[cfg(unix)]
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
        Ok(Self::in_dir(dir, "agent.sock"))
    }

    /// `%LOCALAPPDATA%\repohive-agent\<host>`.
    #[cfg(windows)]
    pub fn resolve() -> anyhow::Result<Self> {
        let state = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| home().map(|home| home.join("AppData").join("Local")))
            .context("the home folder is unknown")?;
        let host = safe_name(&crate::host::hostname());
        Ok(Self::in_dir(
            state.join("repohive-agent").join(host),
            "agent.port",
        ))
    }

    fn in_dir(dir: PathBuf, socket: &str) -> Self {
        Self {
            socket: dir.join(socket),
            lock: dir.join("agent.lock"),
            log: dir.join("agent.log"),
            dir,
        }
    }

    /// Creates the folder (private to the user) or checks that it is.
    pub fn prepare(&self) -> anyhow::Result<()> {
        private_dir_builder()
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
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other("no folder"))?;
    private_dir_builder().create(dir)?;
    #[cfg(unix)]
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other("no file name"))?;
    let temporary = dir.join(format!(".{}.tmp", name.to_string_lossy()));
    let mut file = private_file().write(true).truncate(true).open(&temporary)?;
    #[cfg(unix)]
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(data)?;
    file.sync_all()?;
    fs::rename(&temporary, path)
}

/// A builder of folders only the user can open (on Unix).
pub fn private_dir_builder() -> fs::DirBuilder {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder
}

/// Options that create a file only the user can open (on Unix).
pub fn private_file() -> fs::OpenOptions {
    let mut options = fs::File::options();
    options.create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

/// Refuses a folder that another user owns or could write to.
#[cfg(unix)]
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

/// On Windows the folder must be a real folder, not a link elsewhere; who
/// may open it comes from `%LOCALAPPDATA%`.
#[cfg(windows)]
pub fn check_private(dir: &Path) -> anyhow::Result<()> {
    let metadata =
        fs::symlink_metadata(dir).with_context(|| format!("could not read {}", dir.display()))?;
    if !metadata.is_dir() {
        bail!("{} is not a folder", dir.display());
    }
    Ok(())
}

pub fn home() -> Option<PathBuf> {
    let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

/// The real path of something that exists; on Windows without the `\\?\`
/// prefix, which Claude Code and git do not take.
pub fn canonical(path: impl AsRef<Path>) -> std::io::Result<PathBuf> {
    let path = fs::canonicalize(path)?;
    Ok(PathBuf::from(domain::workspace::plain_path(
        &path.to_string_lossy(),
    )))
}

/// This program where it is installed, for the hooks and status line of new
/// sessions. A daemon whose file an upload replaced (the same version in
/// another build) still runs from the old file: Linux names it
/// "… (deleted)", Windows by the name it was moved aside to, which the next
/// upload removes. The installed path holds the new file.
pub fn executable() -> std::io::Result<PathBuf> {
    installed(std::env::current_exe()?)
}

fn installed(exe: PathBuf) -> std::io::Result<PathBuf> {
    let name = exe
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let replaced = if cfg!(windows) {
        name.starts_with("old-") && name.ends_with(".exe")
    } else {
        name.ends_with(" (deleted)")
    };
    if !replaced {
        return Ok(exe);
    }
    let own = if cfg!(windows) {
        "repohive-agent.exe"
    } else {
        "repohive-agent"
    };
    let path = exe.with_file_name(own);
    if path.is_file() {
        Ok(path)
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("{} was replaced and is gone", exe.display()),
        ))
    }
}

#[cfg(unix)]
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
    fn a_replaced_program_is_found_where_it_is_installed() {
        let dir = std::env::temp_dir().join(format!("rh-installed-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (own, replaced) = if cfg!(windows) {
            ("repohive-agent.exe", "old-1234.exe")
        } else {
            ("repohive-agent", "repohive-agent (deleted)")
        };
        let running = dir.join(own);
        assert_eq!(installed(running.clone()).unwrap(), running);
        assert!(installed(dir.join(replaced)).is_err());
        fs::write(&running, b"").unwrap();
        assert_eq!(installed(dir.join(replaced)).unwrap(), running);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn private_files_are_replaced() {
        let root = std::env::temp_dir().join(format!("rh-replace-{}", std::process::id()));
        let file = root.join("a").join("data.json");
        write_private(&file, b"one").unwrap();
        write_private(&file, b"two").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"two");
        check_private(&root.join("a")).unwrap();
        assert!(check_private(&file).is_err());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn host_names_are_safe_in_paths() {
        assert_eq!(safe_name("build-01.example.com"), "build-01.example.com");
        assert_eq!(safe_name("../../etc"), ".._.._etc");
        assert_eq!(safe_name(".."), "host");
        assert_eq!(safe_name(""), "host");
    }

    #[test]
    #[cfg(unix)]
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
    #[cfg(unix)]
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
