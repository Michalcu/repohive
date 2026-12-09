//! Splitting a unified diff into lines for display.

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum LineKind {
    /// `diff --git`, `index`, `---`, `+++` and similar.
    Meta,
    Hunk,
    Added,
    Removed,
    Context,
}

impl LineKind {
    pub fn code(self) -> &'static str {
        match self {
            LineKind::Meta => "meta",
            LineKind::Hunk => "hunk",
            LineKind::Added => "added",
            LineKind::Removed => "removed",
            LineKind::Context => "context",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DiffLine {
    pub kind: LineKind,
    pub text: String,
    pub old_number: Option<u32>,
    pub new_number: Option<u32>,
}

/// Classifies the lines of `git diff` output and numbers them.
pub fn parse_diff(text: &str) -> Vec<DiffLine> {
    let mut lines = Vec::new();
    let mut old = 0u32;
    let mut new = 0u32;
    let mut in_hunk = false;
    for raw in text.lines() {
        let (kind, old_number, new_number) = if raw.starts_with("@@") {
            if let Some((o, n)) = hunk_start(raw) {
                old = o;
                new = n;
            }
            in_hunk = true;
            (LineKind::Hunk, None, None)
        } else if raw.starts_with("diff ") {
            in_hunk = false;
            (LineKind::Meta, None, None)
        } else if !in_hunk {
            (LineKind::Meta, None, None)
        } else if raw.starts_with('+') {
            new += 1;
            (LineKind::Added, None, Some(new))
        } else if raw.starts_with('-') {
            old += 1;
            (LineKind::Removed, Some(old), None)
        } else if raw.starts_with('\\') {
            (LineKind::Meta, None, None)
        } else {
            old += 1;
            new += 1;
            (LineKind::Context, Some(old), Some(new))
        };
        lines.push(DiffLine {
            kind,
            text: raw.to_owned(),
            old_number,
            new_number,
        });
    }
    lines
}

fn hunk_start(header: &str) -> Option<(u32, u32)> {
    // @@ -12,3 +12,4 @@ context
    let mut parts = header.split(' ');
    parts.next()?;
    let old = parts.next()?.strip_prefix('-')?;
    let new = parts.next()?.strip_prefix('+')?;
    let first = |range: &str| range.split(',').next()?.parse::<u32>().ok();
    Some((first(old)?.saturating_sub(1), first(new)?.saturating_sub(1)))
}

/// A diff that shows a whole new file as added.
pub fn added_file(path: &str, content: &str) -> Vec<DiffLine> {
    let mut lines = vec![DiffLine {
        kind: LineKind::Meta,
        text: format!("new file {path}"),
        old_number: None,
        new_number: None,
    }];
    lines.extend(content.lines().enumerate().map(|(index, line)| DiffLine {
        kind: LineKind::Added,
        text: format!("+{line}"),
        old_number: None,
        new_number: Some(index as u32 + 1),
    }));
    lines
}

/// Lines added and removed in a changed file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LineCount {
    pub added: u32,
    pub removed: u32,
}

/// Parses `git diff --numstat -z`: per file `added<TAB>removed<TAB>path<NUL>`,
/// for a rename `added<TAB>removed<TAB><NUL>old<NUL>new<NUL>`. Binary files
/// (`-` counts) are left out. Paths are those of the new side.
pub fn parse_numstat(output: &[u8]) -> Vec<(String, LineCount)> {
    let mut found = Vec::new();
    let mut fields = output.split(|byte| *byte == 0);
    while let Some(record) = fields.next() {
        if record.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(record);
        let mut parts = text.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let path = if path.is_empty() {
            // A rename: the old path, then the new one.
            let _old = fields.next();
            match fields.next() {
                Some(new) => String::from_utf8_lossy(new).into_owned(),
                None => break,
            }
        } else {
            path.to_owned()
        };
        if let (Ok(added), Ok(removed)) = (added.parse(), removed.parse()) {
            found.push((path, LineCount { added, removed }));
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numstat_with_renames_and_binaries() {
        let output = b"3\t1\tsrc/a.rs\0-\t-\timg.png\x002\t0\t\0old name.rs\0new name.rs\0";
        assert_eq!(
            parse_numstat(output),
            [
                (
                    "src/a.rs".to_owned(),
                    LineCount {
                        added: 3,
                        removed: 1
                    }
                ),
                (
                    "new name.rs".to_owned(),
                    LineCount {
                        added: 2,
                        removed: 0
                    }
                ),
            ]
        );
        assert!(parse_numstat(b"").is_empty());
    }

    #[test]
    fn numbers_hunk_lines() {
        let text = "diff --git a/x b/x\nindex 1..2 100644\n--- a/x\n+++ b/x\n@@ -2,3 +2,3 @@ fn\n a\n-b\n+c\n d\n";
        let lines = parse_diff(text);
        let kinds: Vec<LineKind> = lines.iter().map(|line| line.kind).collect();
        assert_eq!(
            kinds,
            [
                LineKind::Meta,
                LineKind::Meta,
                LineKind::Meta,
                LineKind::Meta,
                LineKind::Hunk,
                LineKind::Context,
                LineKind::Removed,
                LineKind::Added,
                LineKind::Context
            ]
        );
        assert_eq!(
            (lines[5].old_number, lines[5].new_number),
            (Some(2), Some(2))
        );
        assert_eq!(lines[6].old_number, Some(3));
        assert_eq!(lines[7].new_number, Some(3));
        assert_eq!(
            (lines[8].old_number, lines[8].new_number),
            (Some(4), Some(4))
        );
    }
}
