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

#[cfg(test)]
mod tests {
    use super::*;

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
