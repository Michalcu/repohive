//! Finding text in a terminal and its history (Ctrl+Shift+F). Matches are
//! plain text, case-insensitive unless the text has capitals; the current one
//! becomes the selection, so it shows highlighted and can be copied.

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Direction, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::Term;
use alacritty_terminal::term::search::{Match, RegexIter, RegexSearch};

/// At most this many matches are counted.
const MAX_MATCHES: usize = 9999;

pub struct Search {
    regex: RegexSearch,
    /// Start of the match shown; matches move as output arrives, so the
    /// next one is found from here.
    current: Option<Point>,
}

/// Which match is shown and how many there are; (0, 0) for none.
pub type Position = (usize, usize);

impl Search {
    /// A search for `text`; `None` for empty text.
    pub fn new(text: &str) -> Option<Search> {
        if text.is_empty() {
            return None;
        }
        let regex = RegexSearch::new(&escape(text)).ok()?;
        Some(Search {
            regex,
            current: None,
        })
    }

    /// Shows the match nearest to the bottom.
    pub fn first<T: EventListener>(&mut self, term: &mut Term<T>) -> Position {
        let matches = all_matches(term, &mut self.regex);
        self.show(term, &matches, matches.len().checked_sub(1))
    }

    /// Shows the next match up (older output), or down with `down`; past
    /// the last one it starts again at the other end.
    pub fn step<T: EventListener>(&mut self, term: &mut Term<T>, down: bool) -> Position {
        let matches = all_matches(term, &mut self.regex);
        if matches.is_empty() {
            return self.show(term, &matches, None);
        }
        let index = match self.current {
            None => matches.len() - 1,
            Some(current) if down => matches
                .iter()
                .position(|found| *found.start() > current)
                .unwrap_or(0),
            Some(current) => matches
                .iter()
                .rposition(|found| *found.start() < current)
                .unwrap_or(matches.len() - 1),
        };
        self.show(term, &matches, Some(index))
    }

    fn show<T: EventListener>(
        &mut self,
        term: &mut Term<T>,
        matches: &[Match],
        index: Option<usize>,
    ) -> Position {
        let Some(found) = index.and_then(|index| matches.get(index)) else {
            self.current = None;
            term.selection = None;
            return (0, 0);
        };
        self.current = Some(*found.start());
        let mut selection = Selection::new(SelectionType::Simple, *found.start(), Side::Left);
        selection.update(*found.end(), Side::Right);
        term.selection = Some(selection);
        term.scroll_to_point(*found.start());
        (index.unwrap_or(0) + 1, matches.len())
    }
}

fn all_matches<T>(term: &Term<T>, regex: &mut RegexSearch) -> Vec<Match> {
    let start = Point::new(Line(-(term.history_size() as i32)), Column(0));
    let end = Point::new(
        Line(term.screen_lines() as i32 - 1),
        Column(term.columns().saturating_sub(1)),
    );
    RegexIter::new(start, end, Direction::Right, term, regex)
        .take(MAX_MATCHES)
        .collect()
}

/// Text as a regular expression that matches it literally.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len() * 2);
    for c in text.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::vte::ansi::Processor;

    fn term(bytes: &[u8]) -> Term<VoidListener> {
        let config = Config {
            scrolling_history: 100,
            ..Config::default()
        };
        let mut term = Term::new(config, &TermSize::new(20, 3), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, bytes);
        term
    }

    fn selected(term: &Term<VoidListener>) -> String {
        term.selection_to_string().unwrap_or_default()
    }

    #[test]
    fn finds_text_in_history_up_and_down() {
        let mut term = term(b"a.b one\r\nfoo\r\nA.B two\r\nbar\r\nbaz\r\nqux");
        assert!(term.history_size() > 0);
        let mut search = Search::new("a.b").unwrap();
        // Lower case matches any case; the dot is literal.
        assert_eq!(search.first(&mut term), (2, 2));
        assert_eq!(selected(&term), "A.B");
        assert_eq!(search.step(&mut term, false), (1, 2));
        assert_eq!(selected(&term), "a.b");
        // Past the oldest it starts again at the newest.
        assert_eq!(search.step(&mut term, false), (2, 2));
        assert_eq!(search.step(&mut term, true), (1, 2));

        let mut search = Search::new("A.B").unwrap();
        assert_eq!(search.first(&mut term), (1, 1));
        let mut search = Search::new("nothing").unwrap();
        assert_eq!(search.first(&mut term), (0, 0));
        assert!(term.selection.is_none());
        assert!(Search::new("").is_none());
    }
}
