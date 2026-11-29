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

#[cfg(test)]
mod tests {
    use super::*;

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
