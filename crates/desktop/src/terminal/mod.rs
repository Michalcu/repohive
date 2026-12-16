//! The terminal view: shows one terminal at a time and forwards input to it.

pub mod font;
pub mod input;
pub mod render;
pub mod search;

use std::sync::Arc;
use std::time::{Duration, Instant};

use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::Flags;
use infrastructure::terminal::{GridSize, Terminal};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

use font::FontSet;
use input::{KeyAction, Modifiers, MouseButton, MouseKind};
use render::{Frame, Overlay};

/// Space left of the first column, in logical pixels.
const PADDING: f32 = 6.0;
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// The program in the terminal is resized only after the view kept its size
/// this long; resizing on every step of a drag makes full-screen programs
/// redraw constantly.
const RESIZE_SETTLE: Duration = Duration::from_millis(150);

/// Something the view asks the app to do.
pub enum Request {
    None,
    Copy(String),
    Paste,
    /// Ctrl+V in the terminal of a session on another computer: its
    /// program cannot reach this computer's clipboard.
    PasteImage,
    OpenUrl(String),
}

pub struct TerminalView {
    terminal: Option<Arc<Terminal>>,
    fonts: FontSet,
    font_family: String,
    font_size: f32,
    scale: f32,
    logical: (f32, f32),
    frame: Frame,
    focused: bool,
    dirty: bool,
    /// Multiplies wheel steps for programs that track the mouse.
    pub scroll_speed: f32,
    scroll_rest: f32,
    pressed: Option<MouseButton>,
    /// The link under a left press; opened when the button is released on it.
    link_press: Option<(Point, String)>,
    /// The pointer is over a link (shows the hand cursor).
    link_hover: bool,
    /// The cell under the pointer, for highlighting the link there.
    hover_point: Option<Point>,
    selecting: bool,
    last_click: Option<(Instant, Point)>,
    /// When the view size last changed while the terminal still has the old one.
    resize_pending: Option<Instant>,
    search: Option<search::Search>,
}

impl TerminalView {
    pub fn new(font_family: &str, font_size: f32) -> Self {
        Self {
            terminal: None,
            fonts: FontSet::new(font_family, font_size),
            font_family: font_family.to_owned(),
            font_size,
            scale: 1.0,
            logical: (0.0, 0.0),
            frame: Frame::new(1, 1),
            focused: false,
            dirty: true,
            scroll_speed: 3.0,
            scroll_rest: 0.0,
            pressed: None,
            link_press: None,
            link_hover: false,
            hover_point: None,
            selecting: false,
            last_click: None,
            resize_pending: None,
            search: None,
        }
    }

    /// Shows another terminal, or none.
    pub fn attach(&mut self, terminal: Option<Arc<Terminal>>) {
        let same = match (&self.terminal, &terminal) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        self.terminal = terminal;
        self.pressed = None;
        self.selecting = false;
        self.search = None;
        self.resize_terminal();
        self.dirty = true;
    }

    pub fn set_font(&mut self, family: &str, size: f32) {
        if family == self.font_family && (size - self.font_size).abs() < f32::EPSILON {
            return;
        }
        self.font_family = family.to_owned();
        self.font_size = size;
        self.rebuild_fonts();
    }

    fn rebuild_fonts(&mut self) {
        self.fonts = FontSet::new(&self.font_family, self.font_size * self.scale);
        self.resize_terminal();
        self.dirty = true;
    }

    /// The size of the view changed (logical pixels) or the window moved to
    /// a screen with another scale factor.
    pub fn set_geometry(&mut self, width: f32, height: f32, scale: f32) {
        let scale = if scale > 0.0 { scale } else { 1.0 };
        let scale_changed = (scale - self.scale).abs() > f32::EPSILON;
        self.scale = scale;
        let logical = (width.max(1.0), height.max(1.0));
        if logical == self.logical && !scale_changed {
            return;
        }
        self.logical = logical;
        if scale_changed {
            self.rebuild_fonts();
        } else {
            self.resize_pending = Some(Instant::now());
        }
        self.dirty = true;
    }

    /// Resizes the terminal once the view stopped changing size.
    pub fn settle_resize(&mut self) {
        if self
            .resize_pending
            .is_some_and(|since| since.elapsed() >= RESIZE_SETTLE)
        {
            self.resize_pending = None;
            self.resize_terminal();
            self.dirty = true;
        }
    }

    /// The grid size that fits the view.
    pub fn grid_size(&self) -> GridSize {
        let metrics = self.fonts.metrics;
        let width = self.logical.0 * self.scale - 2.0 * PADDING * self.scale;
        let height = self.logical.1 * self.scale;
        GridSize {
            cols: ((width / metrics.width as f32).floor() as u16).max(2),
            rows: ((height / metrics.height as f32).floor() as u16).max(1),
        }
    }

    fn resize_terminal(&mut self) {
        if let Some(terminal) = &self.terminal {
            terminal.resize(self.grid_size());
        }
    }

    pub fn set_focused(&mut self, focused: bool) {
        if self.focused != focused {
            self.focused = focused;
            self.dirty = true;
            if let Some(terminal) = &self.terminal {
                let mode = *terminal.screen().lock().expect("screen poisoned").mode();
                if mode.contains(TermMode::FOCUS_IN_OUT) {
                    let _ = terminal.write(if focused { b"\x1b[I" } else { b"\x1b[O" });
                }
            }
        }
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Renders a new frame when something changed.
    pub fn render(&mut self) -> Option<Image> {
        if !self.dirty {
            return None;
        }
        self.dirty = false;
        let width = (self.logical.0 * self.scale).round().max(1.0) as u32;
        let height = (self.logical.1 * self.scale).round().max(1.0) as u32;
        if self.frame.width != width || self.frame.height != height {
            self.frame = Frame::new(width, height);
        }
        let overlay = Overlay {
            focused: self.focused,
            padding: (PADDING * self.scale).round() as u32,
            hover: self.hover_point,
        };
        match &self.terminal {
            Some(terminal) => {
                let screen = terminal.screen().lock().expect("screen poisoned");
                render::render(&screen, &mut self.fonts, &mut self.frame, &overlay);
            }
            None => {
                let bg = render::BACKGROUND;
                for pixel in self.frame.pixels.as_chunks_mut::<4>().0 {
                    pixel.copy_from_slice(&[bg.r, bg.g, bg.b, 255]);
                }
            }
        }
        let buffer =
            SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&self.frame.pixels, width, height);
        Some(Image::from_rgba8(buffer))
    }

    fn mode(&self) -> TermMode {
        self.terminal
            .as_ref()
            .map(|terminal| *terminal.screen().lock().expect("screen poisoned").mode())
            .unwrap_or_default()
    }

    pub fn key(&mut self, text: &str, modifiers: Modifiers) -> (bool, Request) {
        let Some(terminal) = self.terminal.clone() else {
            return (false, Request::None);
        };
        let mode = self.mode();
        match input::key_action(text, modifiers, mode) {
            KeyAction::Send(bytes) => {
                self.scroll_to_bottom();
                let _ = terminal.write(&bytes);
                (true, Request::None)
            }
            KeyAction::ControlV if terminal.is_mirror() => (true, Request::PasteImage),
            KeyAction::ControlV => {
                self.scroll_to_bottom();
                let _ = terminal.write(b"\x16");
                (true, Request::None)
            }
            KeyAction::Ignore => (false, Request::None),
        }
    }

    /// The selected text, if any.
    pub fn selection_text(&self) -> Option<String> {
        let terminal = self.terminal.as_ref()?;
        let screen = terminal.screen().lock().expect("screen poisoned");
        screen.selection_to_string()
    }

    /// Pages through the history; false (the key goes to the program) when
    /// a full-screen program shows a view without history.
    pub fn scroll_page(&mut self, up: bool) -> bool {
        let Some(terminal) = self.terminal.clone() else {
            return false;
        };
        if self.mode().contains(TermMode::ALT_SCREEN) {
            return false;
        }
        let mut screen = terminal.screen().lock().expect("screen poisoned");
        screen.scroll_display(if up { Scroll::PageUp } else { Scroll::PageDown });
        self.dirty = true;
        true
    }

    /// Searches for text (Ctrl+Shift+F) and shows the newest match.
    pub fn search(&mut self, text: &str) -> search::Position {
        self.search = search::Search::new(text);
        let Some(terminal) = self.terminal.clone() else {
            return (0, 0);
        };
        let mut screen = terminal.screen().lock().expect("screen poisoned");
        self.dirty = true;
        match self.search.as_mut() {
            Some(search) => search.first(&mut screen),
            None => {
                screen.selection = None;
                (0, 0)
            }
        }
    }

    /// The next match up, or down with `down`.
    pub fn search_step(&mut self, down: bool) -> search::Position {
        let (Some(terminal), Some(search)) = (self.terminal.clone(), self.search.as_mut()) else {
            return (0, 0);
        };
        let mut screen = terminal.screen().lock().expect("screen poisoned");
        self.dirty = true;
        search.step(&mut screen, down)
    }

    /// The search bar closed; the match stays selected.
    pub fn search_end(&mut self) {
        self.search = None;
    }

    /// Sends bytes as typed.
    pub fn send(&mut self, bytes: &[u8]) {
        if let Some(terminal) = self.terminal.clone() {
            self.scroll_to_bottom();
            let _ = terminal.write(bytes);
        }
    }

    /// Writes pasted text, wrapped for bracketed paste when the program asks.
    pub fn paste(&mut self, text: &str) {
        let Some(terminal) = self.terminal.clone() else {
            return;
        };
        let mode = self.mode();
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        self.scroll_to_bottom();
        if mode.contains(TermMode::BRACKETED_PASTE) {
            let clean = text.replace("\x1b[201~", "");
            let _ = terminal.write(format!("\x1b[200~{clean}\x1b[201~").as_bytes());
        } else {
            let _ = terminal.write(text.as_bytes());
        }
    }

    fn scroll_to_bottom(&mut self) {
        if let Some(terminal) = &self.terminal {
            let mut screen = terminal.screen().lock().expect("screen poisoned");
            if screen.grid().display_offset() != 0 {
                screen.scroll_display(Scroll::Bottom);
                self.dirty = true;
            }
        }
    }

    /// The cell under a point in logical pixels, in viewport coordinates.
    fn cell_at(&self, x: f32, y: f32) -> (usize, usize, Side) {
        let metrics = self.fonts.metrics;
        let px = (x * self.scale - PADDING * self.scale).max(0.0);
        let py = (y * self.scale).max(0.0);
        // The screen's own size: a remote terminal takes the size it asked
        // for only when the agent answers, and a fullscreen window asks for
        // many more columns at once.
        let (columns, lines) = self
            .terminal
            .as_ref()
            .map(|t| {
                let screen = t.screen().lock().expect("screen poisoned");
                let grid = screen.grid();
                (grid.columns(), grid.screen_lines())
            })
            .unwrap_or((1, 1));
        let column = ((px / metrics.width as f32) as usize).min(columns.max(1) - 1);
        let line = ((py / metrics.height as f32) as usize).min(lines.max(1) - 1);
        let within = px - column as f32 * metrics.width as f32;
        let side = if within < metrics.width as f32 / 2.0 {
            Side::Left
        } else {
            Side::Right
        };
        (column, line, side)
    }

    fn grid_point(&self, column: usize, line: usize) -> Point {
        let offset = self
            .terminal
            .as_ref()
            .map(|t| {
                t.screen()
                    .lock()
                    .expect("screen poisoned")
                    .grid()
                    .display_offset()
            })
            .unwrap_or(0);
        Point::new(Line(line as i32 - offset as i32), Column(column))
    }

    pub fn pointer(
        &mut self,
        kind: MouseKind,
        button: Option<MouseButton>,
        x: f32,
        y: f32,
        modifiers: Modifiers,
    ) -> Request {
        let Some(terminal) = self.terminal.clone() else {
            return Request::None;
        };
        let mode = self.mode();
        let (column, line, side) = self.cell_at(x, y);
        let tracking = mode.intersects(TermMode::MOUSE_MODE) && !modifiers.shift;

        match kind {
            MouseKind::Press => {
                let Some(button) = button else {
                    return Request::None;
                };
                self.pressed = Some(button);
                self.link_press = None;
                if button == MouseButton::Left {
                    let point = self.grid_point(column, line);
                    let url = url_at(&terminal.screen().lock().expect("screen poisoned"), point);
                    if let Some(url) = url {
                        if modifiers.control {
                            return Request::OpenUrl(url);
                        }
                        // Opened on release, unless the press turns into a drag.
                        self.link_press = Some((point, url));
                        if tracking {
                            return Request::None;
                        }
                    }
                }
                if tracking {
                    if let Some(report) =
                        input::mouse_report(button, kind, column, line, modifiers, mode)
                    {
                        let _ = terminal.write(&report);
                    }
                    return Request::None;
                }
                if button == MouseButton::Left {
                    let point = self.grid_point(column, line);
                    let now = Instant::now();
                    let double = self.last_click.is_some_and(|(at, last)| {
                        now.duration_since(at) < DOUBLE_CLICK && last == point
                    });
                    self.last_click = Some((now, point));
                    let ty = if double {
                        SelectionType::Semantic
                    } else {
                        SelectionType::Simple
                    };
                    let mut screen = terminal.screen().lock().expect("screen poisoned");
                    screen.selection = Some(Selection::new(ty, point, side));
                    self.selecting = !double;
                    self.dirty = true;
                } else if button == MouseButton::Middle {
                    return Request::Paste;
                }
                Request::None
            }
            MouseKind::Motion => {
                if self.selecting {
                    let point = self.grid_point(column, line);
                    let mut screen = terminal.screen().lock().expect("screen poisoned");
                    if let Some(selection) = screen.selection.as_mut() {
                        selection.update(point, side);
                        self.dirty = true;
                    }
                } else if tracking
                    && let Some(button) = self.pressed
                    && let Some(report) =
                        input::mouse_report(button, kind, column, line, modifiers, mode)
                {
                    let _ = terminal.write(&report);
                }
                Request::None
            }
            MouseKind::Release => {
                let button = self.pressed.take();
                if let Some((pressed_at, url)) = self.link_press.take()
                    && button == Some(MouseButton::Left)
                    && self.grid_point(column, line) == pressed_at
                {
                    if self.selecting {
                        self.selecting = false;
                        let mut screen = terminal.screen().lock().expect("screen poisoned");
                        screen.selection = None;
                        self.dirty = true;
                    }
                    return Request::OpenUrl(url);
                }
                if self.selecting {
                    self.selecting = false;
                    let mut screen = terminal.screen().lock().expect("screen poisoned");
                    // A plain click without dragging leaves no selection.
                    let empty = screen.selection.as_ref().is_some_and(|s| s.is_empty());
                    if empty {
                        screen.selection = None;
                        self.dirty = true;
                    }
                } else if tracking
                    && let Some(button) = button
                    && let Some(report) =
                        input::mouse_report(button, kind, column, line, modifiers, mode)
                {
                    let _ = terminal.write(&report);
                }
                Request::None
            }
        }
    }

    /// The pointer moved without a pressed button; returns whether it is over
    /// a link.
    pub fn hover(&mut self, x: f32, y: f32) -> bool {
        let Some(terminal) = self.terminal.clone() else {
            self.link_hover = false;
            return false;
        };
        let (column, line, _) = self.cell_at(x, y);
        let point = self.grid_point(column, line);
        let over_link =
            url_at(&terminal.screen().lock().expect("screen poisoned"), point).is_some();
        let hover_point = over_link.then_some(point);
        if hover_point != self.hover_point {
            self.hover_point = hover_point;
            self.dirty = true;
        }
        self.link_hover = over_link;
        over_link
    }

    /// Wheel scrolling; `delta_y` in logical pixels, positive up.
    pub fn scroll(&mut self, delta_y: f32, x: f32, y: f32, modifiers: Modifiers) {
        let Some(terminal) = self.terminal.clone() else {
            return;
        };
        let line_height = self.fonts.metrics.height as f32 / self.scale;
        self.scroll_rest += delta_y / line_height;
        let steps = self.scroll_rest.trunc() as i32;
        if steps == 0 {
            return;
        }
        self.scroll_rest -= steps as f32;
        let mode = self.mode();
        let (column, line, _) = self.cell_at(x, y);

        if mode.intersects(TermMode::MOUSE_MODE) && !modifiers.shift {
            // Programs that track the mouse scroll themselves, one report per
            // step; repeating the report makes the wheel faster.
            let button = if steps > 0 {
                MouseButton::WheelUp
            } else {
                MouseButton::WheelDown
            };
            let count = (steps.unsigned_abs() as f32 * self.scroll_speed / 3.0)
                .round()
                .max(1.0) as usize;
            let mut bytes = Vec::new();
            for _ in 0..count {
                if let Some(report) =
                    input::mouse_report(button, MouseKind::Press, column, line, modifiers, mode)
                {
                    bytes.extend_from_slice(&report);
                }
            }
            let _ = terminal.write(&bytes);
        } else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
            let arrow: &[u8] = match (steps > 0, mode.contains(TermMode::APP_CURSOR)) {
                (true, true) => b"\x1bOA",
                (true, false) => b"\x1b[A",
                (false, true) => b"\x1bOB",
                (false, false) => b"\x1b[B",
            };
            let _ = terminal.write(&arrow.repeat(steps.unsigned_abs() as usize));
        } else {
            let mut screen = terminal.screen().lock().expect("screen poisoned");
            screen.scroll_display(Scroll::Delta(steps));
            self.dirty = true;
        }
    }

    /// Whether the terminal has its own history (shows the scrollbar).
    pub fn scroll_state(&self) -> Option<(usize, usize, usize)> {
        let terminal = self.terminal.as_ref()?;
        let screen = terminal.screen().lock().expect("screen poisoned");
        let grid = screen.grid();
        let history = grid.history_size();
        (history > 0).then(|| (grid.display_offset(), history, grid.screen_lines()))
    }
}

/// The http(s) link that covers a cell, if any.
/// The link that covers a cell: an OSC 8 hyperlink, or an http(s) address
/// in the text, also when it wraps over several lines.
fn url_at<T: alacritty_terminal::event::EventListener>(
    screen: &alacritty_terminal::Term<T>,
    point: Point,
) -> Option<String> {
    let grid = screen.grid();
    let columns = grid.columns();
    if point.line < grid.topmost_line()
        || point.line > grid.bottommost_line()
        || point.column.0 >= columns
    {
        return None;
    }
    if let Some(link) = grid[point.line][point.column].hyperlink() {
        // Other schemes (file:, smb:, application handlers) could act on
        // this computer on behalf of whatever printed the link.
        return is_web_link(link.uri()).then(|| link.uri().to_owned());
    }
    let wraps = |line: Line| {
        grid[line][Column(columns - 1)]
            .flags
            .contains(Flags::WRAPLINE)
    };
    let mut first = point.line;
    while first > grid.topmost_line() && wraps(first - 1) {
        first -= 1;
    }
    let mut last = point.line;
    while last < grid.bottommost_line() && wraps(last) {
        last += 1;
    }
    let mut text = Vec::new();
    let mut offset = 0;
    let mut line = first;
    loop {
        if line == point.line {
            offset = text.len() + point.column.0;
        }
        let row = &grid[line];
        text.extend((0..columns).map(|column| row[Column(column)].c));
        if line == last {
            break;
        }
        line += 1;
    }
    find_url(&text, offset)
}

fn find_url(text: &[char], column: usize) -> Option<String> {
    url_ranges(text)
        .into_iter()
        .find(|(start, end)| (*start..*end).contains(&column))
        .map(|(start, end)| text[start..end].iter().collect())
}

/// Whether a link may be opened: only http and https addresses.
pub fn is_web_link(uri: &str) -> bool {
    let lower = uri.get(..8).unwrap_or(uri).to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

/// The http(s) addresses in a line of text, as `start..end` character ranges.
pub fn url_ranges(text: &[char]) -> Vec<(usize, usize)> {
    let stop = |ch: char| {
        ch.is_whitespace()
            || matches!(
                ch,
                '"' | '\'' | '<' | '>' | '`' | '(' | ')' | '[' | ']' | '{' | '}'
            )
    };
    let mut ranges = Vec::new();
    let mut index = 0;
    while index < text.len() {
        if stop(text[index]) {
            index += 1;
            continue;
        }
        let start = index;
        while index < text.len() && !stop(text[index]) {
            index += 1;
        }
        let token = &text[start..index];
        let Some(begin) = find_scheme(token) else {
            continue;
        };
        let mut end = token.len();
        while end > begin && matches!(token[end - 1], '.' | ',' | ';' | ':' | '!' | '?') {
            end -= 1;
        }
        if end - begin > "https://".len() {
            ranges.push((start + begin, start + end));
        }
    }
    ranges
}

fn find_scheme(token: &[char]) -> Option<usize> {
    let matches_at = |at: usize, scheme: &str| {
        scheme
            .chars()
            .enumerate()
            .all(|(offset, ch)| token.get(at + offset) == Some(&ch))
    };
    (0..token.len()).find(|&at| matches_at(at, "https://") || matches_at(at, "http://"))
}

#[cfg(test)]
mod tests {
    use super::{find_url, url_at};
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::index::{Column, Line, Point};
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::term::{Config, Term};
    use alacritty_terminal::vte::ansi::Processor;

    fn screen(columns: usize, bytes: &[u8]) -> Term<VoidListener> {
        let mut term = Term::new(Config::default(), &TermSize::new(columns, 5), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, bytes);
        term
    }

    #[test]
    fn finds_wrapped_and_osc8_links() {
        // 20 columns: the address wraps onto the second line.
        let term = screen(20, b"go https://example.com/abc/def done");
        let expected = Some("https://example.com/abc/def".to_owned());
        assert_eq!(url_at(&term, Point::new(Line(0), Column(5))), expected);
        assert_eq!(url_at(&term, Point::new(Line(1), Column(2))), expected);
        assert_eq!(url_at(&term, Point::new(Line(0), Column(0))), None);
        // A point past the right edge, as while a window grows.
        assert_eq!(url_at(&term, Point::new(Line(0), Column(500))), None);

        let term = screen(
            40,
            b"see \x1b]8;;https://example.org/x\x1b\\the docs\x1b]8;;\x1b\\ now",
        );
        assert_eq!(
            url_at(&term, Point::new(Line(0), Column(6))).as_deref(),
            Some("https://example.org/x")
        );
        assert_eq!(url_at(&term, Point::new(Line(0), Column(1))), None);

        let term = screen(40, b"\x1b]8;;file:///etc/passwd\x1b\\open me\x1b]8;;\x1b\\");
        assert_eq!(url_at(&term, Point::new(Line(0), Column(2))), None);
    }

    #[test]
    fn opens_only_web_links() {
        assert!(super::is_web_link("https://example.org"));
        assert!(super::is_web_link("HTTP://example.org"));
        assert!(!super::is_web_link("file:///etc/passwd"));
        assert!(!super::is_web_link("smb://server/share"));
        assert!(!super::is_web_link("vscode://open?x"));
        assert!(!super::is_web_link("http:"));
    }

    #[test]
    fn finds_all_urls_in_a_line() {
        let text: Vec<char> = "a http://x.org/1, b (https://y.org/2) https://"
            .chars()
            .collect();
        let found: Vec<String> = super::url_ranges(&text)
            .into_iter()
            .map(|(start, end)| text[start..end].iter().collect())
            .collect();
        assert_eq!(found, ["http://x.org/1", "https://y.org/2"]);
    }

    #[test]
    fn finds_url_under_cursor() {
        let text: Vec<char> = "see https://example.com/a?b=1. ok".chars().collect();
        assert_eq!(
            find_url(&text, 10).as_deref(),
            Some("https://example.com/a?b=1")
        );
        assert_eq!(find_url(&text, 1), None);
    }
}
