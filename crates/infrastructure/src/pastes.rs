//! Files pasted into a session's terminal (Ctrl+V with files copied in a
//! file manager). A copy goes into the workspace, so that Claude Code reads it
//! without reaching outside the project: `.repohive/pastes/<id>/<name>`, a
//! folder of its own per file so that equal names never clash. The app copies
//! files of a local workspace; the agent writes those it is sent for a
//! workspace on its computer.
//!
//! `.repohive` holds a `.gitignore` of `*`, so nothing of it is ever
//! committed. Nothing here follows a symbolic link: a workspace could carry
//! `.repohive` as a link to somewhere else.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, bail};

/// The largest file accepted.
pub const MAX_FILE: u64 = 25 * 1024 * 1024;
/// The most one paste may carry, all files together.
pub const MAX_TOTAL: u64 = 100 * 1024 * 1024;
/// The most files one paste may carry.
pub const MAX_FILES: usize = 20;
/// How much of a file goes to the agent in one request.
pub const CHUNK: usize = 1024 * 1024;
/// Pasted files are removed after this long.
const KEEP: Duration = Duration::from_secs(7 * 24 * 3600);
/// Files of uploads that never finished are removed after this long.
const KEEP_PARTIAL: Duration = Duration::from_secs(3600);
/// Length of the hexadecimal name of a paste's folder.
const ID_LEN: usize = 12;
const PARTIAL: &str = ".partial";

fn root(workspace: &Path) -> PathBuf {
    workspace.join(".repohive")
}

fn folder(workspace: &Path) -> PathBuf {
    root(workspace).join("pastes")
}

/// A file name as given by the other side, made safe: its last part only,
/// without control characters; never empty, `.` or `..`.
pub fn sanitize_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = last.chars().filter(|c| !c.is_control()).collect();
    let clean = clean.trim();
    if clean.is_empty() || clean.chars().all(|c| c == '.') {
        return "file".to_owned();
    }
    // Long names are cut on a character boundary, the extension kept.
    if clean.len() > 200 {
        let extension = Path::new(clean)
            .extension()
            .and_then(|extension| extension.to_str())
            .filter(|extension| extension.len() <= 16)
            .map(|extension| format!(".{extension}"))
            .unwrap_or_default();
        let mut end = 200 - extension.len();
        while !clean.is_char_boundary(end) {
            end -= 1;
        }
        return format!("{}{extension}", &clean[..end]);
    }
    clean.to_owned()
}

/// A folder that must be a real folder: made when missing, refused when it
/// is a link or a file.
fn real_dir(path: &Path) -> anyhow::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => bail!("{} is not a folder", path.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(path).with_context(|| format!("could not create {}", path.display()))
        }
        Err(error) => Err(error).with_context(|| format!("could not read {}", path.display())),
    }
}

/// Makes `.repohive/pastes` with the `.gitignore`.
fn prepare(workspace: &Path) -> anyhow::Result<PathBuf> {
    if !workspace.is_dir() {
        bail!("the workspace {} is not there", workspace.display());
    }
    let root = root(workspace);
    real_dir(&root)?;
    let ignore = root.join(".gitignore");
    // create_new does not follow a link that is already there.
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&ignore)
    {
        Ok(mut file) => file
            .write_all(b"# Files pasted into Claude Code sessions by RepoHive.\n*\n")
            .context("could not write .repohive/.gitignore")?,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error).context("could not write .repohive/.gitignore"),
    }
    let folder = folder(workspace);
    real_dir(&folder)?;
    Ok(folder)
}

/// A new folder for one pasted file; old pastes are removed first.
pub fn new_folder(workspace: &Path) -> anyhow::Result<PathBuf> {
    let folder = prepare(workspace)?;
    forget_old(workspace);
    let id = uuid::Uuid::new_v4().simple().to_string();
    let path = folder.join(&id[..ID_LEN]);
    fs::create_dir(&path).with_context(|| format!("could not create {}", path.display()))?;
    Ok(path)
}

/// A new file for an upload under way.
pub fn new_partial(workspace: &Path) -> anyhow::Result<(PathBuf, fs::File)> {
    let partial = prepare(workspace)?.join(PARTIAL);
    real_dir(&partial)?;
    let path = partial.join(uuid::Uuid::new_v4().simple().to_string());
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .with_context(|| format!("could not create {}", path.display()))?;
    Ok((path, file))
}

/// Moves a finished upload to a folder of its own under `name`; returns its
/// path relative to the workspace.
pub fn finish(workspace: &Path, partial: &Path, name: &str) -> anyhow::Result<String> {
    let target = new_folder(workspace)?.join(sanitize_name(name));
    fs::rename(partial, &target)
        .with_context(|| format!("could not move to {}", target.display()))?;
    Ok(relative(workspace, &target))
}

/// Copies a file of this computer into the workspace; returns its path
/// relative to the workspace.
pub fn copy_into(workspace: &Path, source: &Path) -> anyhow::Result<String> {
    let name = source
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let target = new_folder(workspace)?.join(sanitize_name(&name));
    fs::copy(source, &target).with_context(|| format!("could not copy {}", source.display()))?;
    Ok(relative(workspace, &target))
}

/// A path under the workspace as Claude Code is given it: relative, with `/`.
fn relative(workspace: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(workspace).unwrap_or(path);
    relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// A path as typed into Claude Code: in double quotes when it holds
/// anything beyond letters, digits and `._-/`.
pub fn for_prompt(path: &str) -> String {
    let plain = path
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'));
    if plain {
        path.to_owned()
    } else {
        format!("\"{}\"", path.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// Removes pastes older than a week and uploads that never finished. Only
/// folders named as this module names them are touched, never a link.
pub fn forget_old(workspace: &Path) {
    let folder = folder(workspace);
    if !fs::symlink_metadata(&folder).is_ok_and(|metadata| metadata.is_dir()) {
        return;
    }
    let Ok(entries) = fs::read_dir(&folder) else {
        return;
    };
    let now = SystemTime::now();
    let older = |metadata: &fs::Metadata, keep: Duration| {
        metadata
            .modified()
            .is_ok_and(|modified| now.duration_since(modified).unwrap_or_default() > keep)
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        if name == PARTIAL {
            for file in fs::read_dir(entry.path()).into_iter().flatten().flatten() {
                if fs::symlink_metadata(file.path())
                    .is_ok_and(|metadata| metadata.is_file() && older(&metadata, KEEP_PARTIAL))
                {
                    let _ = fs::remove_file(file.path());
                }
            }
            continue;
        }
        let ours = name.len() == ID_LEN && name.chars().all(|c| c.is_ascii_hexdigit());
        if ours && older(&metadata, KEEP) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rh-pastes-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn names_are_made_safe() {
        assert_eq!(sanitize_name("report.pdf"), "report.pdf");
        assert_eq!(sanitize_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_name("a\\b\\c.txt"), "c.txt");
        assert_eq!(sanitize_name("bad\nname\u{7}.txt"), "badname.txt");
        assert_eq!(sanitize_name(".."), "file");
        assert_eq!(sanitize_name(""), "file");
        assert_eq!(sanitize_name("dir/"), "file");
        let long = format!("{}.tar.gz", "ž".repeat(150));
        let cut = sanitize_name(&long);
        assert!(cut.len() <= 200 && cut.ends_with(".gz"), "{cut}");
    }

    #[test]
    fn files_are_copied_into_the_workspace() {
        let dir = temp("copy");
        let workspace = dir.join("work");
        fs::create_dir(&workspace).unwrap();
        let source = dir.join("my notes.txt");
        fs::write(&source, "hello").unwrap();
        let first = copy_into(&workspace, &source).unwrap();
        let second = copy_into(&workspace, &source).unwrap();
        assert_ne!(first, second);
        assert!(first.starts_with(".repohive/pastes/") && first.ends_with("/my notes.txt"));
        assert_eq!(fs::read_to_string(workspace.join(&first)).unwrap(), "hello");
        let ignore = fs::read_to_string(workspace.join(".repohive/.gitignore")).unwrap();
        assert!(ignore.lines().any(|line| line == "*"));
        assert_eq!(
            for_prompt(&first),
            format!("\"{first}\""),
            "a space is quoted"
        );
        assert_eq!(
            for_prompt(".repohive/pastes/ab/a-b.txt"),
            ".repohive/pastes/ab/a-b.txt"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn uploads_are_moved_into_place() {
        let dir = temp("upload");
        let (partial, mut file) = new_partial(&dir).unwrap();
        file.write_all(b"data").unwrap();
        drop(file);
        let path = finish(&dir, &partial, "../x.bin").unwrap();
        assert!(path.ends_with("/x.bin"), "{path}");
        assert_eq!(fs::read(dir.join(&path)).unwrap(), b"data");
        assert!(!partial.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_folder_is_refused() {
        let dir = temp("link");
        let elsewhere = dir.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        let workspace = dir.join("work");
        fs::create_dir(&workspace).unwrap();
        std::os::unix::fs::symlink(&elsewhere, workspace.join(".repohive")).unwrap();
        let source = dir.join("a.txt");
        fs::write(&source, "a").unwrap();
        assert!(copy_into(&workspace, &source).is_err());
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_old_pastes_are_forgotten() {
        let dir = temp("forget");
        let source = dir.join("a.txt");
        fs::write(&source, "a").unwrap();
        let kept = copy_into(&dir, &source).unwrap();
        let pastes = dir.join(".repohive/pastes");
        let old = pastes.join("0123456789ab");
        let foreign = pastes.join("keep-me");
        fs::create_dir(&old).unwrap();
        fs::create_dir(&foreign).unwrap();
        let long_ago = SystemTime::now() - Duration::from_secs(30 * 24 * 3600);
        for path in [&old, &foreign] {
            fs::File::open(path)
                .unwrap()
                .set_modified(long_ago)
                .unwrap();
        }
        forget_old(&dir);
        assert!(!old.exists());
        assert!(foreign.exists(), "a folder not named as ours stays");
        assert!(dir.join(kept).exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
