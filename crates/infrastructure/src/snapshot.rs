//! The state of an emulated screen as data, so that a terminal running on
//! another computer can be shown from where its output stands.
//!
//! The grid (cells with colors, wide characters and hyperlinks, plus some
//! history) travels as it is; modes that decide how keys and the mouse are
//! encoded are restored with the sequences that set them.

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::{Dimensions, Grid};
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::Cell;
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vte::ansi::{CursorShape, Processor};
use serde::{Deserialize, Serialize};

use crate::terminal::GridSize;

/// Lines of history a snapshot carries above the screen.
pub const SNAPSHOT_HISTORY: usize = 1_000;

/// The most a snapshot may take once unpacked; anything bigger is refused,
/// so that a hostile agent cannot make the app allocate without limit.
const MAX_UNPACKED: usize = 64 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
pub struct ScreenSnapshot {
    pub size: (u16, u16),
    grid: Grid<Cell>,
    cursor: (i32, usize),
    mode: u32,
    cursor_shape: u8,
    cursor_blinking: bool,
}

impl ScreenSnapshot {
    pub fn of<T>(term: &Term<T>, history: usize) -> Self {
        let mut grid = term.grid().clone();
        grid.update_history(history);
        let cursor = term.grid().cursor.point;
        let style = term.cursor_style();
        ScreenSnapshot {
            size: (term.columns() as u16, term.screen_lines() as u16),
            grid,
            cursor: (cursor.line.0, cursor.column.0),
            mode: term.mode().bits(),
            cursor_shape: match style.shape {
                CursorShape::Block => 0,
                CursorShape::Underline => 1,
                CursorShape::Beam => 2,
                CursorShape::HollowBlock => 3,
                CursorShape::Hidden => 4,
            },
            cursor_blinking: style.blinking,
        }
    }

    /// The snapshot packed for the wire. Cells repeat their colors and
    /// flags, so it compresses to a small fraction.
    pub fn to_bytes(&self) -> Vec<u8> {
        let raw = postcard::to_stdvec(self).expect("snapshots serialize");
        miniz_oxide::deflate::compress_to_vec(&raw, 1)
    }

    pub fn from_bytes(data: &[u8]) -> Result<Self, String> {
        let raw = miniz_oxide::inflate::decompress_to_vec_with_limit(data, MAX_UNPACKED)
            .map_err(|error| format!("bad snapshot: {error}"))?;
        postcard::from_bytes(&raw).map_err(|error| format!("bad snapshot: {error}"))
    }

    /// Makes `term` show the snapshot; output that followed the snapshot can
    /// be fed to it afterwards.
    pub fn apply<T: EventListener>(self, term: &mut Term<T>) {
        let (cols, rows) = self.size;
        if self.grid.columns() != cols as usize || self.grid.screen_lines() != rows as usize {
            return;
        }
        term.resize(GridSize { cols, rows });
        let mode = TermMode::from_bits_truncate(self.mode);
        if mode.contains(TermMode::ALT_SCREEN) != term.mode().contains(TermMode::ALT_SCREEN) {
            term.swap_alt();
        }
        let mut parser: Processor = Processor::new();
        parser.advance(
            term,
            &mode_sequences(mode, self.cursor_shape, self.cursor_blinking),
        );
        *term.grid_mut() = self.grid;
        let (line, column) = self.cursor;
        let line = line.clamp(0, rows as i32 - 1);
        let column = column.min(cols as usize - 1);
        term.grid_mut().cursor.point = Point::new(Line(line), Column(column));
    }
}

/// The sequences that put a terminal into `mode`.
fn mode_sequences(mode: TermMode, cursor_shape: u8, blinking: bool) -> Vec<u8> {
    const PRIVATE: [(TermMode, u16); 12] = [
        (TermMode::APP_CURSOR, 1),
        (TermMode::ORIGIN, 6),
        (TermMode::LINE_WRAP, 7),
        (TermMode::SHOW_CURSOR, 25),
        (TermMode::MOUSE_REPORT_CLICK, 1000),
        (TermMode::MOUSE_DRAG, 1002),
        (TermMode::MOUSE_MOTION, 1003),
        (TermMode::FOCUS_IN_OUT, 1004),
        (TermMode::UTF8_MOUSE, 1005),
        (TermMode::SGR_MOUSE, 1006),
        (TermMode::ALTERNATE_SCROLL, 1007),
        (TermMode::BRACKETED_PASTE, 2004),
    ];
    let mut out = String::new();
    for (flag, code) in PRIVATE {
        let state = if mode.contains(flag) { 'h' } else { 'l' };
        out.push_str(&format!("\x1b[?{code}{state}"));
    }
    out.push_str(if mode.contains(TermMode::INSERT) {
        "\x1b[4h"
    } else {
        "\x1b[4l"
    });
    out.push_str(if mode.contains(TermMode::LINE_FEED_NEW_LINE) {
        "\x1b[20h"
    } else {
        "\x1b[20l"
    });
    out.push_str(if mode.contains(TermMode::APP_KEYPAD) {
        "\x1b="
    } else {
        "\x1b>"
    });
    let keyboard = [
        (TermMode::DISAMBIGUATE_ESC_CODES, 1),
        (TermMode::REPORT_EVENT_TYPES, 2),
        (TermMode::REPORT_ALTERNATE_KEYS, 4),
        (TermMode::REPORT_ALL_KEYS_AS_ESC, 8),
        (TermMode::REPORT_ASSOCIATED_TEXT, 16),
    ]
    .iter()
    .filter(|(flag, _)| mode.contains(*flag))
    .map(|(_, bit)| bit)
    .sum::<u32>();
    out.push_str(&format!("\x1b[={keyboard};1u"));
    // DECSCUSR: 1/2 block, 3/4 underline, 5/6 bar (odd blinks).
    let shape = match cursor_shape {
        1 => 4,
        2 => 6,
        _ => 2,
    } - u8::from(blinking);
    out.push_str(&format!("\x1b[{shape} q"));
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::Config;

    use super::*;

    fn term(cols: u16, rows: u16) -> Term<VoidListener> {
        let config = Config {
            scrolling_history: 10_000,
            ..Config::default()
        };
        Term::new(config, &GridSize { cols, rows }, VoidListener)
    }

    fn feed(term: &mut Term<VoidListener>, bytes: &[u8]) {
        let mut parser: Processor = Processor::new();
        parser.advance(term, bytes);
    }

    fn text(term: &Term<VoidListener>) -> Vec<String> {
        let grid = term.grid();
        (grid.topmost_line().0..=grid.bottommost_line().0)
            .map(|line| {
                let row = &grid[Line(line)];
                (0..grid.columns()).map(|c| row[Column(c)].c).collect()
            })
            .collect()
    }

    /// What the next output does must not depend on whether the terminal
    /// saw everything or started from a snapshot.
    fn assert_same(a: &Term<VoidListener>, b: &Term<VoidListener>) {
        assert_eq!(text(a), text(b));
        assert_eq!(a.mode(), b.mode());
        assert_eq!(a.grid().cursor.point, b.grid().cursor.point);
        assert_eq!(a.cursor_style(), b.cursor_style());
        let cell = |t: &Term<VoidListener>| t.grid()[Line(0)][Column(0)].clone();
        assert_eq!(cell(a), cell(b));
    }

    #[test]
    fn a_snapshot_continues_like_the_original() {
        let mut original = term(30, 5);
        for line in 0..40 {
            feed(&mut original, format!("history line {line}\r\n").as_bytes());
        }
        feed(
            &mut original,
            b"\x1b[1;31mred\x1b[0m \xe4\xb8\xad wide \x1b]8;;https://example.org\x1b\\link\x1b]8;;\x1b\\\r\n",
        );
        feed(&mut original, b"\x1b[?2004h\x1b[?1000h\x1b[?1006h\x1b[5 q");
        feed(&mut original, b"prompt> ");

        let data = ScreenSnapshot::of(&original, SNAPSHOT_HISTORY).to_bytes();
        let mut copy = term(80, 24);
        ScreenSnapshot::from_bytes(&data).unwrap().apply(&mut copy);
        assert_same(&original, &copy);
        assert!(
            copy.mode()
                .contains(TermMode::SGR_MOUSE | TermMode::BRACKETED_PASTE)
        );

        let more = b"typed\r\nnext \x1b[2;5Hmoved\x1b[?1000l";
        feed(&mut original, more);
        feed(&mut copy, more);
        assert_same(&original, &copy);
    }

    #[test]
    fn alternate_screen_is_restored() {
        let mut original = term(20, 4);
        feed(
            &mut original,
            b"shell\r\n\x1b[?1049h\x1b[Hfull screen app\x1b[?25l",
        );
        let data = ScreenSnapshot::of(&original, 100).to_bytes();
        let mut copy = term(20, 4);
        ScreenSnapshot::from_bytes(&data).unwrap().apply(&mut copy);
        assert_same(&original, &copy);
        assert!(copy.mode().contains(TermMode::ALT_SCREEN));
        assert!(!copy.mode().contains(TermMode::SHOW_CURSOR));

        let more = b"\x1b[2;1Hsecond line";
        feed(&mut original, more);
        feed(&mut copy, more);
        assert_same(&original, &copy);
    }

    #[test]
    fn snapshots_are_small() {
        let mut original = term(200, 50);
        for line in 0..3000 {
            let text = format!(
                "\x1b[38;2;200;180;{}m● line {line} typical output\x1b[0m and plain text\r\n",
                line % 255
            );
            feed(&mut original, text.as_bytes());
        }
        let data = ScreenSnapshot::of(&original, SNAPSHOT_HISTORY).to_bytes();
        eprintln!("snapshot of 1000 + 50 lines: {} bytes", data.len());
        assert!(data.len() < 400_000, "{} bytes", data.len());
        let mut copy = term(200, 50);
        ScreenSnapshot::from_bytes(&data).unwrap().apply(&mut copy);
        let visible = |t: &Term<VoidListener>| text(t).split_off(t.grid().history_size());
        assert_eq!(visible(&original), visible(&copy));
        assert_eq!(copy.grid().history_size(), SNAPSHOT_HISTORY);
    }

    #[test]
    fn history_is_limited() {
        let mut original = term(10, 3);
        for line in 0..500 {
            feed(&mut original, format!("{line}\r\n").as_bytes());
        }
        let snapshot = ScreenSnapshot::of(&original, 50);
        assert_eq!(snapshot.grid.history_size(), 50);
        assert!(ScreenSnapshot::from_bytes(b"garbage").is_err());
    }
}
