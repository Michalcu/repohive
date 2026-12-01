//! Parsing `git status --porcelain=v2 --branch -z`.

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ChangeStatus {
    Modified,
    Added,
    Deleted,
    Renamed,
    Untracked,
    Conflict,
    Ignored,
}

impl ChangeStatus {
    /// A one-letter mark and a stable name for the user interface.
    pub fn code(self) -> &'static str {
        match self {
            ChangeStatus::Modified => "modified",
            ChangeStatus::Added => "added",
            ChangeStatus::Deleted => "deleted",
            ChangeStatus::Renamed => "renamed",
            ChangeStatus::Untracked => "untracked",
            ChangeStatus::Conflict => "conflict",
            ChangeStatus::Ignored => "ignored",
        }
    }

    pub fn letter(self) -> &'static str {
        match self {
            ChangeStatus::Modified => "M",
            ChangeStatus::Added => "A",
            ChangeStatus::Deleted => "D",
            ChangeStatus::Renamed => "R",
            ChangeStatus::Untracked => "?",
            ChangeStatus::Conflict => "U",
            ChangeStatus::Ignored => "!",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileChange {
    /// Relative to the repository, `/` separated; untracked or ignored
    /// directories end with `/`.
    pub path: String,
    pub orig_path: Option<String>,
    pub status: ChangeStatus,
    pub submodule: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BranchInfo {
    /// `None` before the first commit.
    pub oid: Option<String>,
    /// `None` when HEAD is detached.
    pub head: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RepoStatus {
    pub branch: BranchInfo,
    pub changes: Vec<FileChange>,
    /// Ignored paths (files or directories ending with `/`).
    pub ignored: Vec<String>,
}

/// Parses NUL-separated porcelain v2 output.
pub fn parse_status(output: &[u8]) -> RepoStatus {
    let text = String::from_utf8_lossy(output);
    let mut tokens = text.split('\0').filter(|token| !token.is_empty());
    let mut status = RepoStatus::default();
    while let Some(record) = tokens.next() {
        if let Some(header) = record.strip_prefix("# ") {
            parse_header(header, &mut status.branch);
            continue;
        }
        let kind = record.as_bytes()[0];
        match kind {
            b'1' | b'2' | b'u' => {
                let fields_before_path = match kind {
                    b'1' => 8,
                    b'2' => 9,
                    _ => 10,
                };
                let mut parts = record.splitn(fields_before_path + 1, ' ');
                let fields: Vec<&str> = parts.by_ref().take(fields_before_path).collect();
                let Some(path) = parts.next() else { continue };
                if fields.len() < 3 {
                    continue;
                }
                let xy = fields[1].as_bytes();
                let submodule = fields[2].starts_with('S');
                let orig_path = if kind == b'2' {
                    tokens.next().map(str::to_owned)
                } else {
                    None
                };
                let change_status = match kind {
                    b'u' => ChangeStatus::Conflict,
                    b'2' => ChangeStatus::Renamed,
                    _ => classify(xy),
                };
                status.changes.push(FileChange {
                    path: path.to_owned(),
                    orig_path,
                    status: change_status,
                    submodule,
                });
            }
            b'?' => status.changes.push(FileChange {
                path: record[2..].to_owned(),
                orig_path: None,
                status: ChangeStatus::Untracked,
                submodule: false,
            }),
            b'!' => status.ignored.push(record[2..].to_owned()),
            _ => {}
        }
    }
    status
}

fn classify(xy: &[u8]) -> ChangeStatus {
    if xy.contains(&b'D') {
        ChangeStatus::Deleted
    } else if xy.contains(&b'A') {
        ChangeStatus::Added
    } else {
        ChangeStatus::Modified
    }
}

fn parse_header(header: &str, branch: &mut BranchInfo) {
    let (name, value) = header.split_once(' ').unwrap_or((header, ""));
    match name {
        "branch.oid" => branch.oid = (value != "(initial)").then(|| value.to_owned()),
        "branch.head" => branch.head = (value != "(detached)").then(|| value.to_owned()),
        "branch.upstream" => branch.upstream = Some(value.to_owned()),
        "branch.ab" => {
            for part in value.split(' ') {
                if let Some(ahead) = part.strip_prefix('+') {
                    branch.ahead = ahead.parse().unwrap_or(0);
                } else if let Some(behind) = part.strip_prefix('-') {
                    branch.behind = behind.parse().unwrap_or(0);
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OID: &str = "1234567890123456789012345678901234567890";

    fn record(parts: &[&str]) -> String {
        parts.join("\0") + "\0"
    }

    #[test]
    fn parses_headers_and_entries() {
        let output = record(&[
            &format!("# branch.oid {OID}"),
            "# branch.head feature/x",
            "# branch.upstream origin/feature/x",
            "# branch.ab +2 -3",
            &format!("1 .M N... 100644 100644 100644 {OID} {OID} src/with space.rs"),
            &format!("1 A. N... 000000 100644 100644 {OID} {OID} added.txt"),
            &format!("1 .D N... 100644 100644 000000 {OID} {OID} gone.txt"),
            &format!("2 R. N... 100644 100644 100644 {OID} {OID} R100 new#name.rs"),
            "old name.rs",
            &format!("u UU N... 100644 100644 100644 100644 {OID} {OID} {OID} conflict.txt"),
            &format!("1 .M SC.. 160000 160000 160000 {OID} {OID} vendor/lib#stable"),
            "? untracked/",
            "! ignored.log",
        ]);
        let status = parse_status(output.as_bytes());
        assert_eq!(status.branch.head.as_deref(), Some("feature/x"));
        assert_eq!(status.branch.oid.as_deref(), Some(OID));
        assert_eq!(status.branch.upstream.as_deref(), Some("origin/feature/x"));
        assert_eq!((status.branch.ahead, status.branch.behind), (2, 3));
        let summary: Vec<(&str, ChangeStatus, bool)> = status
            .changes
            .iter()
            .map(|change| (change.path.as_str(), change.status, change.submodule))
            .collect();
        assert_eq!(
            summary,
            [
                ("src/with space.rs", ChangeStatus::Modified, false),
                ("added.txt", ChangeStatus::Added, false),
                ("gone.txt", ChangeStatus::Deleted, false),
                ("new#name.rs", ChangeStatus::Renamed, false),
                ("conflict.txt", ChangeStatus::Conflict, false),
                ("vendor/lib#stable", ChangeStatus::Modified, true),
                ("untracked/", ChangeStatus::Untracked, false),
            ]
        );
        assert_eq!(status.changes[3].orig_path.as_deref(), Some("old name.rs"));
        assert_eq!(status.ignored, ["ignored.log"]);
    }

    #[test]
    fn detached_and_initial() {
        let output = record(&["# branch.oid (initial)", "# branch.head (detached)"]);
        let status = parse_status(output.as_bytes());
        assert_eq!(status.branch.oid, None);
        assert_eq!(status.branch.head, None);
        assert_eq!(status.branch.upstream, None);
    }
}
