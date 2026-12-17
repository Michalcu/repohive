//! The plan of a session for the plan panel: its Markdown split into blocks
//! that the panel draws one by one (Slint draws inline formatting, but not
//! headings, code blocks or tables), and which blocks changed since the
//! version before.

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Heading,
    Paragraph,
    /// A paragraph of a list item; the first one carries the marker.
    Item,
    Code,
    Quote,
    Rule,
    Table,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Heading => "heading",
            Kind::Paragraph => "paragraph",
            Kind::Item => "item",
            Kind::Code => "code",
            Kind::Quote => "quote",
            Kind::Rule => "rule",
            Kind::Table => "table",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub kind: Kind,
    /// Heading level (1 to 6), or how deep in lists the block is (0 outside).
    pub level: u32,
    /// "•", "1." or a check box on the first paragraph of a list item.
    pub marker: String,
    /// Inline Markdown for headings, paragraphs, items and quotes; empty for
    /// the rest, which show `plain`.
    pub source: String,
    /// The text without markup: shown when `source` cannot be drawn, and
    /// what versions are compared by.
    pub plain: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Same,
    Added,
    Removed,
}

/// A block being collected from inline events.
struct Open {
    kind: Kind,
    level: u32,
    marker: String,
    plain: String,
    start: Option<usize>,
    end: usize,
}

#[derive(Default)]
struct Table {
    rows: Vec<Vec<String>>,
    cell: Option<String>,
}

/// Splits a plan into blocks.
pub fn blocks(markdown: &str) -> Vec<Block> {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut blocks = Vec::new();
    // The next number of each open list; none for bullet lists.
    let mut lists: Vec<Option<u64>> = Vec::new();
    // The marker the next paragraph of the innermost item gets.
    let mut marker: Option<String> = None;
    let mut open: Option<Open> = None;
    let mut code: Option<String> = None;
    let mut table: Option<Table> = None;
    let mut quotes = 0u32;
    let mut heading: Option<u32> = None;

    let finish = |open: &mut Option<Open>, blocks: &mut Vec<Block>| {
        let Some(block) = open.take() else { return };
        let plain = block.plain.trim().to_owned();
        if plain.is_empty() && block.marker.is_empty() {
            return;
        }
        let mut source = block
            .start
            .map(|start| safe_inline(&join_lines(&markdown[start..block.end])))
            .unwrap_or_default();
        if block.kind == Kind::Heading && !source.is_empty() {
            source = format!("**{source}**");
        }
        blocks.push(Block {
            kind: block.kind,
            level: block.level,
            marker: block.marker,
            source,
            plain,
        });
    };

    for (event, range) in Parser::new_ext(markdown, options).into_offset_iter() {
        if let Some(building) = table.as_mut() {
            let ended = matches!(event, Event::End(TagEnd::Table));
            match event {
                Event::Start(Tag::TableHead | Tag::TableRow) => building.rows.push(Vec::new()),
                Event::Start(Tag::TableCell) => building.cell = Some(String::new()),
                Event::End(TagEnd::TableCell) => {
                    let cell = building.cell.take().unwrap_or_default();
                    if let Some(row) = building.rows.last_mut() {
                        row.push(cell.trim().to_owned());
                    }
                }
                Event::Text(text) | Event::Code(text) | Event::InlineHtml(text) => {
                    if let Some(cell) = building.cell.as_mut() {
                        cell.push_str(&text);
                    }
                }
                Event::End(TagEnd::Table) => {
                    let text = format_table(&building.rows);
                    blocks.push(Block {
                        kind: Kind::Table,
                        level: lists.len() as u32,
                        marker: String::new(),
                        source: String::new(),
                        plain: text,
                    });
                }
                _ => {}
            }
            if ended {
                table = None;
            }
            continue;
        }
        if let Some(text) = code.as_mut() {
            match event {
                Event::Text(chunk) => text.push_str(&chunk),
                Event::End(TagEnd::CodeBlock) => {
                    let text = code.take().unwrap_or_default();
                    blocks.push(Block {
                        kind: Kind::Code,
                        level: lists.len() as u32,
                        marker: String::new(),
                        source: String::new(),
                        plain: text.trim_end_matches('\n').to_owned(),
                    });
                }
                _ => {}
            }
            continue;
        }
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                finish(&mut open, &mut blocks);
                heading = Some(level as u32);
            }
            Event::End(TagEnd::Heading(_)) => {
                finish(&mut open, &mut blocks);
                heading = None;
            }
            Event::Start(Tag::Paragraph) | Event::End(TagEnd::Paragraph) => {
                finish(&mut open, &mut blocks);
            }
            Event::Start(Tag::List(first)) => {
                finish(&mut open, &mut blocks);
                lists.push(first);
            }
            Event::End(TagEnd::List(_)) => {
                finish(&mut open, &mut blocks);
                lists.pop();
            }
            Event::Start(Tag::Item) => {
                finish(&mut open, &mut blocks);
                let next = match lists.last_mut() {
                    Some(Some(number)) => {
                        let text = format!("{number}.");
                        *number += 1;
                        text
                    }
                    _ => "•".to_owned(),
                };
                marker = Some(next);
            }
            Event::End(TagEnd::Item) => {
                finish(&mut open, &mut blocks);
                marker = None;
            }
            Event::Start(Tag::BlockQuote(_)) => {
                finish(&mut open, &mut blocks);
                quotes += 1;
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                finish(&mut open, &mut blocks);
                quotes = quotes.saturating_sub(1);
            }
            Event::Start(Tag::CodeBlock(_)) => {
                finish(&mut open, &mut blocks);
                code = Some(String::new());
            }
            Event::Start(Tag::Table(_)) => {
                finish(&mut open, &mut blocks);
                table = Some(Table::default());
            }
            Event::Rule => {
                finish(&mut open, &mut blocks);
                blocks.push(Block {
                    kind: Kind::Rule,
                    level: 0,
                    marker: String::new(),
                    source: String::new(),
                    plain: "---".to_owned(),
                });
            }
            Event::Html(text) => {
                finish(&mut open, &mut blocks);
                let plain = text.trim().to_owned();
                if !plain.is_empty() {
                    blocks.push(Block {
                        kind: Kind::Paragraph,
                        level: lists.len() as u32,
                        marker: String::new(),
                        source: String::new(),
                        plain,
                    });
                }
            }
            Event::TaskListMarker(done) => {
                let block =
                    open.get_or_insert_with(|| start_block(heading, quotes, &lists, marker.take()));
                block.marker = if done { "☑" } else { "☐" }.to_owned();
            }
            Event::Text(_)
            | Event::Code(_)
            | Event::InlineHtml(_)
            | Event::InlineMath(_)
            | Event::SoftBreak
            | Event::HardBreak
            | Event::FootnoteReference(_)
            | Event::Start(_)
            | Event::End(_) => {
                let block =
                    open.get_or_insert_with(|| start_block(heading, quotes, &lists, marker.take()));
                block.start = Some(
                    block
                        .start
                        .map_or(range.start, |start| start.min(range.start)),
                );
                block.end = block.end.max(range.end);
                match event {
                    Event::Text(text) | Event::Code(text) | Event::InlineMath(text) => {
                        block.plain.push_str(&text)
                    }
                    Event::SoftBreak => block.plain.push(' '),
                    Event::HardBreak => block.plain.push('\n'),
                    _ => {}
                }
            }
            Event::DisplayMath(text) => {
                finish(&mut open, &mut blocks);
                blocks.push(Block {
                    kind: Kind::Code,
                    level: lists.len() as u32,
                    marker: String::new(),
                    source: String::new(),
                    plain: text.trim().to_owned(),
                });
            }
        }
    }
    finish(&mut open, &mut blocks);
    blocks
}

fn start_block(
    heading: Option<u32>,
    quotes: u32,
    lists: &[Option<u64>],
    marker: Option<String>,
) -> Open {
    let (kind, level) = match heading {
        Some(level) => (Kind::Heading, level),
        None if quotes > 0 => (Kind::Quote, lists.len() as u32),
        None if !lists.is_empty() => (Kind::Item, lists.len() as u32),
        None => (Kind::Paragraph, 0),
    };
    Open {
        kind,
        level,
        marker: if kind == Kind::Heading {
            String::new()
        } else {
            marker.unwrap_or_default()
        },
        plain: String::new(),
        start: None,
        end: 0,
    }
}

/// The lines of a paragraph as one: in Markdown a line break inside a
/// paragraph is a space (Slint would draw it as a new line), unless it is a
/// hard break (two spaces or a backslash before it).
fn join_lines(text: &str) -> String {
    let mut joined = String::with_capacity(text.len());
    for (index, line) in text.trim().lines().enumerate() {
        let line = if index > 0 { line.trim_start() } else { line };
        if index > 0 {
            let hard = joined.ends_with("  ") || joined.ends_with('\\');
            if joined.ends_with('\\') {
                joined.pop();
            }
            joined.truncate(joined.trim_end().len());
            joined.push(if hard { '\n' } else { ' ' });
        }
        joined.push_str(line);
    }
    joined
}

/// Inline Markdown cut out of a block, made safe to parse on its own: a
/// start that would read as a block (`1.`, `- `, `#`, `>`) is escaped.
fn safe_inline(text: &str) -> String {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let after = text.as_bytes().get(digits).copied();
    let then = text.as_bytes().get(digits + 1).copied();
    if digits > 0 && matches!(after, Some(b'.' | b')')) && matches!(then, None | Some(b' ')) {
        return format!("{}\\{}", &text[..digits], &text[digits..]);
    }
    let first = text.as_bytes().first().copied();
    let second = text.as_bytes().get(1).copied();
    let block_start = match first {
        Some(b'#' | b'>') => true,
        Some(b'-' | b'+' | b'*') => matches!(second, None | Some(b' ')),
        _ => false,
    };
    if block_start {
        format!("\\{text}")
    } else {
        text.to_owned()
    }
}

/// A table as aligned plain text.
fn format_table(rows: &[Vec<String>]) -> String {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> = (0..columns)
        .map(|column| {
            rows.iter()
                .filter_map(|row| row.get(column))
                .map(|cell| cell.chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    let line = |row: &Vec<String>| {
        (0..columns)
            .map(|column| {
                let cell = row.get(column).map(String::as_str).unwrap_or("");
                let pad = widths[column].saturating_sub(cell.chars().count());
                format!("{cell}{}", " ".repeat(pad))
            })
            .collect::<Vec<_>>()
            .join(" │ ")
            .trim_end()
            .to_owned()
    };
    let mut lines = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        lines.push(line(row));
        if index == 0 && rows.len() > 1 {
            lines.push(
                widths
                    .iter()
                    .map(|width| "─".repeat(*width))
                    .collect::<Vec<_>>()
                    .join("─┼─"),
            );
        }
    }
    lines.join("\n")
}

/// The blocks of `new`, with the blocks of `old` that are gone in between,
/// each marked. Blocks are matched by kind and text (longest common
/// subsequence); a changed block shows as removed and added.
pub fn compare(old: &[Block], new: &[Block]) -> Vec<(Block, Change)> {
    let same = |a: &Block, b: &Block| a.kind == b.kind && a.plain == b.plain;
    // Plans are short; a huge one is shown without marks.
    if old.len().saturating_mul(new.len()) > 4_000_000 {
        return new
            .iter()
            .cloned()
            .map(|block| (block, Change::Same))
            .collect();
    }
    let (n, m) = (old.len(), new.len());
    // common[i][j]: the longest common subsequence of old[i..] and new[j..].
    let mut common = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            common[i][j] = if same(&old[i], &new[j]) {
                common[i + 1][j + 1] + 1
            } else {
                common[i + 1][j].max(common[i][j + 1])
            };
        }
    }
    let mut result = Vec::with_capacity(n.max(m));
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && same(&old[i], &new[j]) {
            result.push((new[j].clone(), Change::Same));
            i += 1;
            j += 1;
        } else if i < n && (j == m || common[i + 1][j] >= common[i][j + 1]) {
            result.push((old[i].clone(), Change::Removed));
            i += 1;
        } else {
            result.push((new[j].clone(), Change::Added));
            j += 1;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(blocks: &[Block]) -> Vec<(Kind, u32, &str, &str)> {
        blocks
            .iter()
            .map(|block| {
                (
                    block.kind,
                    block.level,
                    block.marker.as_str(),
                    block.plain.as_str(),
                )
            })
            .collect()
    }

    #[test]
    fn splits_a_plan_into_blocks() {
        let plan = "# Title\n\nSome **bold** text\nwith `code`.\n\n## 1. Step\n\n\
                    - first\n- second\n  - nested\n\n1. one\n2. two\n\n\
                    - [ ] todo\n- [x] done\n\n```rust\nfn main() {}\n```\n\n\
                    > quoted\n\n---\n\n| a | bb |\n|---|---|\n| ccc | d |\n";
        let blocks = blocks(plan);
        assert_eq!(
            kinds(&blocks),
            [
                (Kind::Heading, 1, "", "Title"),
                (Kind::Paragraph, 0, "", "Some bold text with code."),
                (Kind::Heading, 2, "", "1. Step"),
                (Kind::Item, 1, "•", "first"),
                (Kind::Item, 1, "•", "second"),
                (Kind::Item, 2, "•", "nested"),
                (Kind::Item, 1, "1.", "one"),
                (Kind::Item, 1, "2.", "two"),
                (Kind::Item, 1, "☐", "todo"),
                (Kind::Item, 1, "☑", "done"),
                (Kind::Code, 0, "", "fn main() {}"),
                (Kind::Quote, 0, "", "quoted"),
                (Kind::Rule, 0, "", "---"),
                (Kind::Table, 0, "", "a   │ bb\n────┼───\nccc │ d"),
            ]
        );
        // Inline Markdown stays for drawing; a heading is bold and its
        // number is not read as a list.
        assert_eq!(blocks[1].source, "Some **bold** text with `code`.");
        assert_eq!(blocks[2].source, "**1\\. Step**");
        assert_eq!(blocks[3].source, "first");
    }

    #[test]
    fn loose_items_keep_one_marker() {
        let blocks = blocks("- first\n\n  more of it\n\n- second\n");
        assert_eq!(
            kinds(&blocks),
            [
                (Kind::Item, 1, "•", "first"),
                (Kind::Item, 1, "", "more of it"),
                (Kind::Item, 1, "•", "second"),
            ]
        );
    }

    #[test]
    fn lines_of_a_paragraph_are_joined() {
        assert_eq!(join_lines("a token\n  bucket"), "a token bucket");
        assert_eq!(join_lines("first  \nsecond"), "first\nsecond");
        assert_eq!(join_lines("first\\\nsecond"), "first\nsecond");
    }

    #[test]
    fn inline_text_that_looks_like_a_block_is_escaped() {
        assert_eq!(safe_inline("2. step"), "2\\. step");
        assert_eq!(safe_inline("- item"), "\\- item");
        assert_eq!(safe_inline("*emphasis*"), "*emphasis*");
        assert_eq!(safe_inline("2026 plan"), "2026 plan");
        // The escaped text draws as the original.
        let styled = slint::StyledText::from_markdown("2\\. step");
        assert!(styled.is_ok());
    }

    #[test]
    fn marks_added_and_removed_blocks() {
        let old = blocks("# Plan\n\n- keep\n- drop\n\nend\n");
        let new = blocks("# Plan\n\n- keep\n- new\n\nend\n");
        let compared = compare(&old, &new);
        let marks: Vec<(&str, Change)> = compared
            .iter()
            .map(|(block, change)| (block.plain.as_str(), *change))
            .collect();
        assert_eq!(
            marks,
            [
                ("Plan", Change::Same),
                ("keep", Change::Same),
                ("drop", Change::Removed),
                ("new", Change::Added),
                ("end", Change::Same),
            ]
        );
    }
}
