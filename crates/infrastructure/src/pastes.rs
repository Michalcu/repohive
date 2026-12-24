//! Files pasted into the terminal of a remote session (Ctrl+V with files
//! copied in a file manager). The app sends them and the agent keeps them in
//! the workspace on its computer, so that Claude Code there reads them
//! without reaching outside the project: `.repohive/pastes/<id>/<name>`, a
//! folder of its own per file so that equal names never clash. (A local
//! session gets the files' own paths.)
//!
//! A paste is unsent until the session it was pasted into submits a prompt:
//! a prompt with its path keeps it for a week, one without removes it, and
//! an unsent paste goes after an hour. `.repohive` holds a `.gitignore` of
//! `*`, so nothing of it is ever committed. Nothing here follows a symbolic
//! link: a workspace could carry `.repohive` as a link to somewhere else.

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
/// Pasted files are removed this long after they were sent.
const KEEP: Duration = Duration::from_secs(7 * 24 * 3600);
/// Pasted files whose path no prompt carried are removed after this long.
const KEEP_UNSENT: Duration = Duration::from_secs(3600);
/// Files of uploads that never finished are removed after this long.
const KEEP_PARTIAL: Duration = Duration::from_secs(3600);
/// Length of the hexadecimal name of a paste's folder.
const ID_LEN: usize = 12;
const PARTIAL: &str = ".partial";
/// In a paste's folder while no prompt carried its path; holds the key of
/// the session it was pasted into.
const UNSENT: &str = ".unsent";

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

/// Moves a finished upload, pasted into `session`, to a folder of its own
/// under `name`; returns its path relative to the workspace.
pub fn finish(
    workspace: &Path,
    partial: &Path,
    name: &str,
    session: &str,
) -> anyhow::Result<String> {
    let folder = new_folder(workspace)?;
    fs::write(folder.join(UNSENT), session).context("could not mark the paste")?;
    let target = folder.join(sanitize_name(name));
    fs::rename(partial, &target)
        .with_context(|| format!("could not move to {}", target.display()))?;
    Ok(relative(workspace, &target))
}

/// `session` submitted `prompt`: its unsent pastes whose path the prompt
/// carries are kept, the others removed.
pub fn prompt_sent(workspace: &Path, session: &str, prompt: &str) {
    for (id, path) in pastes(workspace) {
        let mark = path.join(UNSENT);
        if !fs::symlink_metadata(&mark).is_ok_and(|metadata| metadata.is_file()) {
            continue;
        }
        if fs::read_to_string(&mark).ok().as_deref() != Some(session) {
            continue;
        }
        if prompt.contains(&format!("pastes/{id}/")) {
            let _ = fs::remove_file(&mark);
        } else {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

/// The paste folders of a workspace with their IDs: real folders named as
/// this module names them.
fn pastes(workspace: &Path) -> Vec<(String, PathBuf)> {
    let folder = folder(workspace);
    if !fs::symlink_metadata(&folder).is_ok_and(|metadata| metadata.is_dir()) {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(&folder) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let ours = name.len() == ID_LEN && name.chars().all(|c| c.is_ascii_hexdigit());
            let dir = fs::symlink_metadata(entry.path()).is_ok_and(|metadata| metadata.is_dir());
            (ours && dir).then(|| (name, entry.path()))
        })
        .collect()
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

/// Removes sent pastes older than a week, unsent ones older than an hour
/// and uploads that never finished. Only folders named as this module names
/// them are touched, never a link.
pub fn forget_old(workspace: &Path) {
    let now = SystemTime::now();
    let older = |path: &Path, keep: Duration| {
        fs::symlink_metadata(path)
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|modified| now.duration_since(modified).unwrap_or_default() > keep)
    };
    for (_, path) in pastes(workspace) {
        let unsent = path.join(UNSENT);
        // The folder changes when the mark goes, so a sent paste counts
        // from when it was sent.
        let expired = if unsent.is_file() {
            older(&unsent, KEEP_UNSENT)
        } else {
            older(&path, KEEP)
        };
        if expired {
            let _ = fs::remove_dir_all(&path);
        }
    }
    let partial = folder(workspace).join(PARTIAL);
    if fs::symlink_metadata(&partial).is_ok_and(|metadata| metadata.is_dir()) {
        for file in fs::read_dir(&partial).into_iter().flatten().flatten() {
            let regular =
                fs::symlink_metadata(file.path()).is_ok_and(|metadata| metadata.is_file());
            if regular && older(&file.path(), KEEP_PARTIAL) {
                let _ = fs::remove_file(file.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder opened to change its times (Windows opens folders only with
    /// backup semantics).
    fn open_dir(path: &Path) -> fs::File {
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            fs::File::options()
                .write(true)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(path)
                .unwrap()
        }
        #[cfg(not(windows))]
        fs::File::open(path).unwrap()
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rh-pastes-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn upload(workspace: &Path, name: &str, session: &str) -> String {
        let (partial, mut file) = new_partial(workspace).unwrap();
        file.write_all(name.as_bytes()).unwrap();
        drop(file);
        let path = finish(workspace, &partial, name, session).unwrap();
        assert!(!partial.exists());
        path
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
    fn paths_are_quoted_for_the_prompt() {
        assert_eq!(
            for_prompt(".repohive/pastes/ab/a-b.txt"),
            ".repohive/pastes/ab/a-b.txt"
        );
        assert_eq!(
            for_prompt("/home/me/my notes.txt"),
            "\"/home/me/my notes.txt\""
        );
        assert_eq!(for_prompt("a\"b"), "\"a\\\"b\"");
    }

    #[test]
    fn uploads_are_moved_into_place() {
        let dir = temp("upload");
        let path = upload(&dir, "../x.bin", "s1");
        assert!(
            path.starts_with(".repohive/pastes/") && path.ends_with("/x.bin"),
            "{path}"
        );
        assert_eq!(fs::read(dir.join(&path)).unwrap(), b"../x.bin");
        let ignore = fs::read_to_string(dir.join(".repohive/.gitignore")).unwrap();
        assert!(ignore.lines().any(|line| line == "*"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_prompt_keeps_its_pastes_and_drops_the_others() {
        let dir = temp("prompt");
        let sent = upload(&dir, "sent.txt", "s1");
        let dropped = upload(&dir, "dropped.txt", "s1");
        let other = upload(&dir, "other.txt", "s2");
        prompt_sent(&dir, "s1", &format!("read {} please", for_prompt(&sent)));
        assert!(dir.join(&sent).exists());
        assert!(!dir.join(&dropped).parent().unwrap().exists());
        assert!(dir.join(&other).exists(), "another session's paste stays");
        // Once sent, a paste stays whatever comes next.
        prompt_sent(&dir, "s1", "something else");
        assert!(dir.join(&sent).exists());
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
        assert!(new_partial(&workspace).is_err());
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_old_pastes_are_forgotten() {
        let dir = temp("forget");
        let fresh = upload(&dir, "a.txt", "s1");
        let unsent = upload(&dir, "b.txt", "s1");
        let pastes = dir.join(".repohive/pastes");
        let old = pastes.join("0123456789ab");
        let foreign = pastes.join("keep-me");
        fs::create_dir(&old).unwrap();
        fs::create_dir(&foreign).unwrap();
        let long_ago = SystemTime::now() - Duration::from_secs(30 * 24 * 3600);
        for path in [&old, &foreign] {
            open_dir(path).set_modified(long_ago).unwrap();
        }
        let two_hours_ago = SystemTime::now() - Duration::from_secs(2 * 3600);
        let mark = dir.join(&unsent).parent().unwrap().join(UNSENT);
        fs::File::options()
            .write(true)
            .open(&mark)
            .unwrap()
            .set_modified(two_hours_ago)
            .unwrap();
        forget_old(&dir);
        assert!(!old.exists());
        assert!(foreign.exists(), "a folder not named as ours stays");
        assert!(!dir.join(&unsent).exists(), "unsent for two hours");
        assert!(dir.join(fresh).exists(), "unsent, but only just");
        let _ = fs::remove_dir_all(&dir);
    }
}
