//! Facts about the computer and its folders.

use std::fs;
use std::path::PathBuf;

use anyhow::Context;
use protocol::{DirEntry, DirListing, HostInfo};

use crate::paths;

/// The most entries a folder listing returns.
const MAX_ENTRIES: usize = 5_000;

#[cfg(windows)]
pub fn hostname() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

#[cfg(unix)]
pub fn hostname() -> String {
    let mut buffer = [0u8; 256];
    // SAFETY: the buffer is valid for its length; gethostname writes a
    // terminated name into it or fails.
    let result = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    if result != 0 {
        return String::new();
    }
    let end = buffer.iter().position(|&b| b == 0).unwrap_or(buffer.len());
    String::from_utf8_lossy(&buffer[..end]).into_owned()
}

pub fn info() -> HostInfo {
    HostInfo {
        agent_version: env!("CARGO_PKG_VERSION").to_owned(),
        hostname: hostname(),
        home: paths::home()
            .map(|home| home.to_string_lossy().into_owned())
            .unwrap_or_default(),
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        kills_user_processes: kills_user_processes(),
    }
}

/// Whether systemd-logind ends the user's processes at logout: set in its
/// configuration and lingering not enabled for the user.
#[cfg(windows)]
fn kills_user_processes() -> bool {
    false
}

#[cfg(unix)]
fn kills_user_processes() -> bool {
    let mut files = vec![PathBuf::from("/etc/systemd/logind.conf")];
    if let Ok(entries) = fs::read_dir("/etc/systemd/logind.conf.d") {
        let mut extra: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        extra.sort();
        files.extend(extra);
    }
    let mut kills = false;
    for file in files {
        let Ok(text) = fs::read_to_string(file) else {
            continue;
        };
        for line in text.lines() {
            if let Some(value) = line.trim().strip_prefix("KillUserProcesses=") {
                kills = matches!(value.trim(), "yes" | "true" | "1" | "on");
            }
        }
    }
    let user = std::env::var("USER").unwrap_or_default();
    kills
        && !std::path::Path::new("/var/lib/systemd/linger")
            .join(user)
            .exists()
}

/// The subfolders of `path`; `~` stands for the home folder, an empty path
/// for the home folder itself. On Windows `/` lists the drives, and a drive
/// root has `/` as its parent.
pub fn list_dir(path: &str) -> anyhow::Result<DirListing> {
    let home = paths::home().unwrap_or_else(|| PathBuf::from("/"));
    let path = path.trim();
    #[cfg(windows)]
    if path == "/" || path == "\\" {
        return Ok(drives());
    }
    // A drive as the drive list names it ("/C:" after the client added a
    // slash, or "C:"): its root.
    #[cfg(windows)]
    let drive_root;
    #[cfg(windows)]
    let path = match path.trim_start_matches('/').as_bytes() {
        [letter, b':'] if letter.is_ascii_alphabetic() => {
            drive_root = format!("{}:\\", *letter as char);
            drive_root.as_str()
        }
        _ => path,
    };
    let requested = if path.is_empty() || path == "~" {
        home
    } else if let Some(rest) = path.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(path)
    };
    if !requested.is_absolute() {
        anyhow::bail!("the path must be absolute");
    }
    let dir = paths::canonical(&requested)
        .with_context(|| format!("{} does not exist", requested.display()))?;
    let mut entries = Vec::new();
    for entry in fs::read_dir(&dir).with_context(|| format!("could not read {}", dir.display()))? {
        let Ok(entry) = entry else { continue };
        // Symbolic links to folders count as folders, as in a file manager.
        if !entry.path().is_dir() || system_entry(&entry) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        entries.push(DirEntry {
            repository: entry.path().join(".git").exists(),
            name,
        });
        if entries.len() >= MAX_ENTRIES {
            break;
        }
    }
    entries.sort_by(|a, b| {
        (a.name.starts_with('.'), a.name.to_lowercase())
            .cmp(&(b.name.starts_with('.'), b.name.to_lowercase()))
    });
    let parent = dir
        .parent()
        .map(|parent| parent.to_string_lossy().into_owned());
    #[cfg(windows)]
    let parent = parent.or_else(|| Some("/".to_owned()));
    Ok(DirListing {
        parent,
        path: dir.to_string_lossy().into_owned(),
        entries,
    })
}

/// Windows' own folders a user does not open (the junctions kept for old
/// programs, like "Documents and Settings", and the recycle bin).
#[cfg(windows)]
fn system_entry(entry: &fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
    entry
        .metadata()
        .is_ok_and(|metadata| metadata.file_attributes() & FILE_ATTRIBUTE_SYSTEM != 0)
}

#[cfg(unix)]
fn system_entry(_entry: &fs::DirEntry) -> bool {
    false
}

/// The drives of the computer, as the folder listing of `/`.
#[cfg(windows)]
fn drives() -> DirListing {
    let entries = (b'A'..=b'Z')
        .map(|letter| format!("{}:", letter as char))
        .filter(|drive| fs::metadata(format!("{drive}\\")).is_ok())
        .map(|name| DirEntry {
            name,
            repository: false,
        })
        .collect();
    DirListing {
        parent: None,
        path: "/".to_owned(),
        entries,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_folders_and_marks_repositories() {
        let root = std::env::temp_dir().join(format!("rh-list-{}", std::process::id()));
        fs::create_dir_all(root.join("b-repo/.git")).unwrap();
        fs::create_dir_all(root.join("A")).unwrap();
        fs::create_dir_all(root.join(".hidden")).unwrap();
        fs::write(root.join("file.txt"), "x").unwrap();
        let listing = list_dir(root.to_str().unwrap()).unwrap();
        let names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["A", "b-repo", ".hidden"]);
        assert!(listing.entries[1].repository && !listing.entries[0].repository);
        let up = list_dir(&root.join("A").join("..").to_string_lossy()).unwrap();
        assert_eq!(up.path, paths::canonical(&root).unwrap().to_string_lossy());
        assert!(!up.path.starts_with(r"\\?\"));
        assert!(list_dir("relative/path").is_err());
        assert!(list_dir(&root.join("missing").to_string_lossy()).is_err());
        #[cfg(windows)]
        {
            let drives = list_dir("/").unwrap();
            assert!(drives.entries.iter().any(|entry| entry.name == "C:"));
            let c = list_dir("/C:").unwrap();
            assert_eq!(c.path, r"C:\");
            assert_eq!(c.parent.as_deref(), Some("/"));
            assert!(
                !c.entries
                    .iter()
                    .any(|entry| entry.name == "Documents and Settings")
            );
        }
        fs::remove_dir_all(&root).unwrap();
    }
}
