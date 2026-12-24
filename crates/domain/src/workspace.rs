//! Identity and appearance of a workspace.

use sha1::{Digest, Sha1};

/// The colors a workspace window can be marked with. All are light enough
/// for dark text.
pub const COLORS: [&str; 8] = [
    "#e5a94a", "#7fd4a0", "#7fb4f0", "#f08ab4", "#b79cf2", "#5fd0d0", "#f0955a", "#b8d45a",
];

const MAX_INITIALS: usize = 3;

/// A short stable identifier of a workspace path: the first 8 bytes of its
/// SHA-1 as hex.
pub fn workspace_id(path: &str) -> String {
    let digest = Sha1::digest(path.as_bytes());
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A Windows path without the `\\?\` prefix that `canonicalize` adds
/// (`\\?\D:\dev` → `D:\dev`, `\\?\UNC\server\share` →
/// `\\server\share`). Programs started in such a folder end up in
/// another one, and Claude Code names its projects after the plain form.
/// Other paths are returned as they are.
pub fn plain_path(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = path.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return rest.to_owned();
        }
    }
    path.to_owned()
}

/// The chosen color if it is one of `COLORS`, otherwise one derived from
/// the path.
pub fn color_of(path: &str, chosen: Option<&str>) -> &'static str {
    if let Some(chosen) = chosen
        && let Some(color) = COLORS
            .iter()
            .find(|color| color.eq_ignore_ascii_case(chosen))
    {
        return color;
    }
    COLORS[(fnv1a(path.as_bytes()) % COLORS.len() as u32) as usize]
}

fn fnv1a(bytes: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in bytes {
        hash ^= *byte as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

/// Shortens a folder name to a few letters: the first letters of its words,
/// or the first two letters of a single word.
pub fn initials(name: &str) -> String {
    let words: Vec<&str> = name
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    match words.as_slice() {
        [] => "?".to_owned(),
        [word] => word.chars().take(2).collect::<String>().to_uppercase(),
        words => words
            .iter()
            .take(MAX_INITIALS)
            .filter_map(|word| word.chars().next())
            .collect::<String>()
            .to_uppercase(),
    }
}

/// The last component of a path, for display.
pub fn folder_name(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(trimmed)
        .to_owned()
}

/// Whether a path is a Windows one (`C:\\…` or `\\\\server\\…`), whichever
/// system this program runs on: a remote workspace may be on Windows.
pub fn is_windows_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || path.starts_with("\\\\")
}

/// `base` and a relative path with `/` separators, joined with the
/// separators of `base`.
pub fn join_path(base: &str, relative: &str) -> String {
    if relative.is_empty() {
        return base.to_owned();
    }
    if is_windows_path(base) {
        format!(
            "{}\\{}",
            base.trim_end_matches(['\\', '/']),
            relative.replace('/', "\\")
        )
    } else {
        format!("{}/{relative}", base.trim_end_matches('/'))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_join_with_their_own_separators() {
        assert_eq!(join_path(r"C:\dev\ws", "src/a.rs"), r"C:\dev\ws\src\a.rs");
        assert_eq!(join_path(r"C:\", "a"), r"C:\a");
        assert_eq!(join_path("/srv/ws/", "src/a.rs"), "/srv/ws/src/a.rs");
        assert_eq!(join_path("/srv/ws", ""), "/srv/ws");
        assert!(is_windows_path(r"\\server\share"));
        assert!(!is_windows_path("/home/x"));
    }

    #[test]
    fn verbatim_windows_paths_become_plain() {
        assert_eq!(plain_path(r"\\?\D:\dev2"), r"D:\dev2");
        assert_eq!(plain_path(r"\\?\UNC\server\share\ws"), r"\\server\share\ws");
        assert_eq!(plain_path(r"D:\dev2"), r"D:\dev2");
        assert_eq!(plain_path("/home/me/ws"), "/home/me/ws");
        // Device paths have no plain form.
        assert_eq!(plain_path(r"\\?\Volume{1234}\ws"), r"\\?\Volume{1234}\ws");
    }

    #[test]
    fn initials_of_names() {
        let cases = [
            ("my_big_app-agent", "MBA"),
            ("agentWorkspace", "AG"),
            ("my project", "MP"),
            ("ž", "Ž"),
            ("---", "?"),
        ];
        for (name, want) in cases {
            assert_eq!(initials(name), want, "{name}");
        }
    }

    #[test]
    fn color_is_stable_and_respects_choice() {
        let derived = color_of("/work/a", None);
        assert_eq!(derived, color_of("/work/a", None));
        assert_eq!(color_of("/work/a", Some("#7fb4f0")), "#7fb4f0");
        assert_eq!(color_of("/work/a", Some("#000000")), derived);
    }

    #[test]
    fn id_is_sixteen_hex_digits() {
        let id = workspace_id("/home/user/work");
        assert_eq!(id.len(), 16);
        assert_eq!(id, workspace_id("/home/user/work"));
        assert_ne!(id, workspace_id("/home/user/work2"));
    }

    #[test]
    fn folder_names() {
        assert_eq!(folder_name("/a/b/"), "b");
        assert_eq!(folder_name("C:\\work\\repo"), "repo");
        assert_eq!(folder_name("/"), "");
    }
}
