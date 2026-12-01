//! Software rendering of the emulated screen into an RGBA frame.

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
use infrastructure::terminal::Screen;

use super::font::{FontSet, Glyph};

pub const FOREGROUND: Rgb = Rgb {
    r: 0xe8,
    g: 0xe9,
    b: 0xec,
};
pub const BACKGROUND: Rgb = Rgb {
    r: 0x16,
    g: 0x17,
    b: 0x1a,
};
const CURSOR: Rgb = Rgb {
    r: 0xd0,
    g: 0xd3,
    b: 0xda,
};
/// Underline of links, and of the link under the pointer.
const LINK: Rgb = Rgb {
    r: 0x4f,
    g: 0x7c,
    b: 0xc8,
};
const LINK_HOVER: Rgb = Rgb {
    r: 0x79,
    g: 0xab,
    b: 0xff,
};
const SELECTION: Rgb = Rgb {
    r: 0x26,
    g: 0x4f,
    b: 0x78,
};

/// The 16 base colors (a dark theme close to the app's palette).
const ANSI: [Rgb; 16] = [
    Rgb {
        r: 0x1d,
        g: 0x1f,
        b: 0x21,
    },
    Rgb {
        r: 0xe5,
        g: 0x53,
        b: 0x4b,
    },
    Rgb {
        r: 0x3f,
        g: 0xb8,
        b: 0x6b,
    },
    Rgb {
        r: 0xe0,
        g: 0xa6,
        b: 0x3a,
    },
    Rgb {
        r: 0x4c,
        g: 0x8d,
        b: 0xff,
    },
    Rgb {
        r: 0xc6,
        g: 0x78,
        b: 0xdd,
    },
    Rgb {
        r: 0x3c,
        g: 0xbc,
        b: 0xc4,
    },
    Rgb {
        r: 0xc8,
        g: 0xca,
        b: 0xd0,
    },
    Rgb {
        r: 0x6e,
        g: 0x71,
        b: 0x79,
    },
    Rgb {
        r: 0xff,
        g: 0x7b,
        b: 0x72,
    },
    Rgb {
        r: 0x6c,
        g: 0xd9,
        b: 0x8f,
    },
    Rgb {
        r: 0xf2,
        g: 0xc5,
        b: 0x5c,
    },
    Rgb {
        r: 0x79,
        g: 0xab,
        b: 0xff,
    },
    Rgb {
        r: 0xd7,
        g: 0x9b,
        b: 0xec,
    },
    Rgb {
        r: 0x6f,
        g: 0xd8,
        b: 0xde,
    },
    Rgb {
        r: 0xf5,
        g: 0xf6,
        b: 0xf8,
    },
];

/// An RGBA image in physical pixels.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl Frame {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![0; (width * height * 4) as usize],
        }
    }

    fn fill(&mut self, x: i32, y: i32, width: u32, height: u32, color: Rgb) {
        let x0 = x.max(0) as u32;
        let y0 = y.max(0) as u32;
        let x1 = ((x + width as i32).max(0) as u32).min(self.width);
        let y1 = ((y + height as i32).max(0) as u32).min(self.height);
        if x0 >= x1 {
            return;
        }
        let pixel = [color.r, color.g, color.b, 255];
        for row in y0..y1 {
            let start = ((row * self.width + x0) * 4) as usize;
            let end = ((row * self.width + x1) * 4) as usize;
            for chunk in self.pixels[start..end].as_chunks_mut::<4>().0 {
                chunk.copy_from_slice(&pixel);
            }
        }
    }

    fn blend(&mut self, x: i32, y: i32, color: Rgb, alpha: u8) {
        if x < 0 || y < 0 || x as u32 >= self.width || y as u32 >= self.height || alpha == 0 {
            return;
        }
        let index = ((y as u32 * self.width + x as u32) * 4) as usize;
        let pixel = &mut self.pixels[index..index + 3];
        let a = alpha as u32;
        pixel[0] = ((color.r as u32 * a + pixel[0] as u32 * (255 - a)) / 255) as u8;
        pixel[1] = ((color.g as u32 * a + pixel[1] as u32 * (255 - a)) / 255) as u8;
        pixel[2] = ((color.b as u32 * a + pixel[2] as u32 * (255 - a)) / 255) as u8;
    }

    fn draw_glyph(&mut self, glyph: &Glyph, origin_x: i32, baseline_y: i32, color: Rgb) {
        let left = origin_x + glyph.left;
        let top = baseline_y - glyph.top;
        for row in 0..glyph.height {
            for column in 0..glyph.width {
                let x = left + column as i32;
                let y = top + row as i32;
                if glyph.color {
                    let index = ((row * glyph.width + column) * 4) as usize;
                    let source = &glyph.data[index..index + 4];
                    let rgb = Rgb {
                        r: source[0],
                        g: source[1],
                        b: source[2],
                    };
                    self.blend(x, y, rgb, source[3]);
                } else {
                    let alpha = glyph.data[(row * glyph.width + column) as usize];
                    self.blend(x, y, color, alpha);
                }
            }
        }
    }
}

/// What the view adds on top of the screen content.
pub struct Overlay {
    pub focused: bool,
    /// Left padding in physical pixels.
    pub padding: u32,
    /// The grid cell under the pointer when it is over a link.
    pub hover: Option<Point>,
}

/// Draws the visible part of the screen.
pub fn render(screen: &Screen, fonts: &mut FontSet, frame: &mut Frame, overlay: &Overlay) {
    let metrics = fonts.metrics;
    let content = screen.renderable_content();
    let colors = content.colors;
    let background = resolve(Color::Named(NamedColor::Background), colors, false);
    frame.fill(0, 0, frame.width, frame.height, background);

    let display_offset = content.display_offset as i32;
    let selection = content.selection;
    let cursor = content.cursor;
    let cell_x = |column: Column| overlay.padding as i32 + (column.0 as u32 * metrics.width) as i32;
    let cell_y = |line: Line| ((line.0 + display_offset) as u32 * metrics.height) as i32;

    // OSC 8 hyperlinks: (point, cells, uri), underlined after the text.
    let mut hyperlinks: Vec<(Point, u32, String)> = Vec::new();
    for indexed in content.display_iter {
        let cell = indexed.cell;
        if let Some(link) = cell.hyperlink()
            && super::is_web_link(link.uri())
            && !cell.flags.contains(Flags::WIDE_CHAR_SPACER)
        {
            let cells = if cell.flags.contains(Flags::WIDE_CHAR) {
                2
            } else {
                1
            };
            hyperlinks.push((indexed.point, cells, link.uri().to_owned()));
        }
        let point = indexed.point;
        if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
            continue;
        }
        let wide = cell.flags.contains(Flags::WIDE_CHAR);
        let cells = if wide { 2 } else { 1 };
        let bold = cell.flags.contains(Flags::BOLD);
        let mut fg = resolve(cell.fg, colors, bold);
        let mut bg = resolve(cell.bg, colors, false);
        if cell.flags.contains(Flags::DIM) {
            fg = dim(fg);
        }
        if cell.flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        let selected = selection.is_some_and(|range| range.contains(point));
        if selected {
            bg = SELECTION;
        }
        let is_cursor =
            point == cursor.point && cursor.shape == CursorShape::Block && overlay.focused;
        if is_cursor {
            bg = colors[NamedColor::Cursor as usize].unwrap_or(CURSOR);
            fg = background;
        }

        let x = cell_x(point.column);
        let y = cell_y(point.line);
        if bg != background {
            frame.fill(x, y, metrics.width * cells, metrics.height, bg);
        }
        if cell.flags.contains(Flags::HIDDEN) {
            continue;
        }
        if cell.c != ' ' && cell.c != '\t' {
            let italic = cell.flags.contains(Flags::ITALIC);
            if !draw_box(
                frame,
                cell.c,
                x,
                y,
                metrics.width,
                metrics.height,
                metrics.stroke,
                fg,
            ) && let Some(glyph) = fonts.glyph(cell.c, bold, italic, cells as u8)
            {
                frame.draw_glyph(&glyph, x, y + metrics.baseline, fg);
            }
        }
        if cell.flags.intersects(Flags::ALL_UNDERLINES) {
            let underline_y = y + metrics.baseline + metrics.underline_offset;
            frame.fill(x, underline_y, metrics.width * cells, metrics.stroke, fg);
            if cell.flags.contains(Flags::DOUBLE_UNDERLINE) {
                frame.fill(
                    x,
                    underline_y + 2 * metrics.stroke as i32,
                    metrics.width * cells,
                    metrics.stroke,
                    fg,
                );
            }
        }
        if cell.flags.contains(Flags::STRIKEOUT) {
            let strike_y = y + metrics.baseline - (metrics.height as i32 / 4);
            frame.fill(x, strike_y, metrics.width * cells, metrics.stroke, fg);
        }
    }

    draw_links(
        screen,
        frame,
        overlay,
        &metrics,
        display_offset,
        &hyperlinks,
    );

    draw_cursor(
        frame,
        cursor.shape,
        cursor.point,
        display_offset,
        overlay,
        colors,
        &metrics,
    );
}

/// Underlines links so that they look clickable: OSC 8 hyperlinks and
/// http(s) addresses in the text, also when they wrap over lines.
fn draw_links(
    screen: &Screen,
    frame: &mut Frame,
    overlay: &Overlay,
    metrics: &super::font::CellMetrics,
    display_offset: i32,
    hyperlinks: &[(Point, u32, String)],
) {
    let underline = |frame: &mut Frame, point: Point, cells: u32, hovered: bool| {
        let row = point.line.0 + display_offset;
        if row < 0 {
            return;
        }
        let x = overlay.padding as i32 + (point.column.0 as u32 * metrics.width) as i32;
        let y = (row as u32 * metrics.height) as i32 + metrics.baseline + metrics.underline_offset;
        let (color, stroke) = if hovered {
            (LINK_HOVER, metrics.stroke * 2)
        } else {
            (LINK, metrics.stroke)
        };
        frame.fill(x, y, metrics.width * cells, stroke, color);
    };

    let hovered_uri = overlay.hover.and_then(|hover| {
        hyperlinks
            .iter()
            .find(|(point, _, _)| *point == hover)
            .map(|(_, _, uri)| uri.as_str())
    });
    for (point, cells, uri) in hyperlinks {
        underline(frame, *point, *cells, Some(uri.as_str()) == hovered_uri);
    }

    let grid = screen.grid();
    let columns = grid.columns();
    let screen_lines = grid.screen_lines() as i32;
    let mut row = 0;
    while row < screen_lines {
        // One logical line: rows joined while the previous one wraps.
        let first = Line(row - display_offset);
        let mut last = first;
        while last.0 + display_offset + 1 < screen_lines
            && grid[last][Column(columns - 1)]
                .flags
                .contains(Flags::WRAPLINE)
        {
            last += 1;
        }
        let mut text = Vec::with_capacity(columns * ((last.0 - first.0) as usize + 1));
        let mut line = first;
        loop {
            let cells = &grid[line];
            text.extend((0..columns).map(|column| cells[Column(column)].c));
            if line == last {
                break;
            }
            line += 1;
        }
        for (start, end) in super::url_ranges(&text) {
            let point_of = |index: usize| {
                Point::new(first + (index / columns) as i32, Column(index % columns))
            };
            let hovered = overlay.hover.is_some_and(|hover| {
                let index =
                    (hover.line.0 - first.0) as i64 * columns as i64 + hover.column.0 as i64;
                hover.line >= first
                    && hover.line <= last
                    && (start as i64..end as i64).contains(&index)
            });
            for index in start..end {
                underline(frame, point_of(index), 1, hovered);
            }
        }
        row = last.0 + display_offset + 1;
    }
}

fn draw_cursor(
    frame: &mut Frame,
    shape: CursorShape,
    point: Point,
    display_offset: i32,
    overlay: &Overlay,
    colors: &Colors,
    metrics: &super::font::CellMetrics,
) {
    let line = point.line.0 + display_offset;
    if line < 0 || shape == CursorShape::Hidden {
        return;
    }
    let color = colors[NamedColor::Cursor as usize].unwrap_or(CURSOR);
    let x = overlay.padding as i32 + (point.column.0 as u32 * metrics.width) as i32;
    let y = (line as u32 * metrics.height) as i32;
    let stroke = metrics.stroke.max(1);
    let shape = if overlay.focused {
        shape
    } else {
        CursorShape::HollowBlock
    };
    match shape {
        CursorShape::Block | CursorShape::Hidden => {}
        CursorShape::Beam => frame.fill(x, y, stroke * 2, metrics.height, color),
        CursorShape::Underline => frame.fill(
            x,
            y + metrics.height as i32 - 2 * stroke as i32,
            metrics.width,
            2 * stroke,
            color,
        ),
        CursorShape::HollowBlock => {
            frame.fill(x, y, metrics.width, stroke, color);
            frame.fill(
                x,
                y + metrics.height as i32 - stroke as i32,
                metrics.width,
                stroke,
                color,
            );
            frame.fill(x, y, stroke, metrics.height, color);
            frame.fill(
                x + metrics.width as i32 - stroke as i32,
                y,
                stroke,
                metrics.height,
                color,
            );
        }
    }
}

/// Box drawing lines are drawn as rectangles so that they join across cells
/// whatever the font and line height.
#[allow(clippy::too_many_arguments)]
fn draw_box(
    frame: &mut Frame,
    ch: char,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    stroke: u32,
    color: Rgb,
) -> bool {
    // (left, right, up, down) arms: 0 none, 1 light, 2 heavy.
    let arms: (u8, u8, u8, u8) = match ch {
        '─' => (1, 1, 0, 0),
        '━' => (2, 2, 0, 0),
        '│' => (0, 0, 1, 1),
        '┃' => (0, 0, 2, 2),
        '┌' | '╭' => (0, 1, 0, 1),
        '┐' | '╮' => (1, 0, 0, 1),
        '└' | '╰' => (0, 1, 1, 0),
        '┘' | '╯' => (1, 0, 1, 0),
        '├' => (0, 1, 1, 1),
        '┤' => (1, 0, 1, 1),
        '┬' => (1, 1, 0, 1),
        '┴' => (1, 1, 1, 0),
        '┼' => (1, 1, 1, 1),
        '╴' => (1, 0, 0, 0),
        '╶' => (0, 1, 0, 0),
        '╵' => (0, 0, 1, 0),
        '╷' => (0, 0, 0, 1),
        '▌' => {
            frame.fill(x, y, width / 2, height, color);
            return true;
        }
        '▐' => {
            frame.fill(x + (width / 2) as i32, y, width - width / 2, height, color);
            return true;
        }
        '█' => {
            frame.fill(x, y, width, height, color);
            return true;
        }
        '▀' => {
            frame.fill(x, y, width, height / 2, color);
            return true;
        }
        '▄' => {
            frame.fill(
                x,
                y + (height / 2) as i32,
                width,
                height - height / 2,
                color,
            );
            return true;
        }
        _ => return false,
    };
    let thickness = |weight: u8| if weight == 2 { stroke * 2 } else { stroke };
    let cx = x + (width / 2) as i32;
    let cy = y + (height / 2) as i32;
    let (left, right, up, down) = arms;
    if left > 0 {
        let t = thickness(left);
        frame.fill(x, cy - (t / 2) as i32, (cx - x) as u32 + t, t, color);
    }
    if right > 0 {
        let t = thickness(right);
        frame.fill(
            cx - (t / 2) as i32,
            cy - (t / 2) as i32,
            (x + width as i32 - cx) as u32 + t,
            t,
            color,
        );
    }
    if up > 0 {
        let t = thickness(up);
        frame.fill(cx - (t / 2) as i32, y, t, (cy - y) as u32 + t, color);
    }
    if down > 0 {
        let t = thickness(down);
        frame.fill(
            cx - (t / 2) as i32,
            cy - (t / 2) as i32,
            t,
            (y + height as i32 - cy) as u32 + t,
            color,
        );
    }
    true
}

fn dim(color: Rgb) -> Rgb {
    Rgb {
        r: (color.r as u32 * 2 / 3) as u8,
        g: (color.g as u32 * 2 / 3) as u8,
        b: (color.b as u32 * 2 / 3) as u8,
    }
}

/// The actual color of a cell color, honouring palette changes made by the
/// program (OSC 4/10/11).
pub fn resolve(color: Color, colors: &Colors, bold: bool) -> Rgb {
    match color {
        Color::Spec(rgb) => rgb,
        Color::Indexed(index) => {
            let index = if bold && index < 8 { index + 8 } else { index };
            colors[index as usize].unwrap_or_else(|| indexed(index))
        }
        Color::Named(named) => {
            let named = if bold { named.to_bright() } else { named };
            if let Some(rgb) = colors[named as usize] {
                return rgb;
            }
            match named {
                NamedColor::Foreground | NamedColor::BrightForeground => FOREGROUND,
                NamedColor::DimForeground => dim(FOREGROUND),
                NamedColor::Background => BACKGROUND,
                NamedColor::Cursor => CURSOR,
                other => {
                    let value = other as usize;
                    if value < 16 {
                        ANSI[value]
                    } else {
                        // Dim variants follow the base colors in the enum.
                        let base = value - NamedColor::DimBlack as usize;
                        dim(ANSI[base.min(7)])
                    }
                }
            }
        }
    }
}

fn indexed(index: u8) -> Rgb {
    match index {
        0..=15 => ANSI[index as usize],
        16..=231 => {
            let value = index - 16;
            let level = |step: u8| if step == 0 { 0 } else { 55 + step * 40 };
            Rgb {
                r: level(value / 36),
                g: level((value / 6) % 6),
                b: level(value % 6),
            }
        }
        _ => {
            let gray = 8 + (index - 232) * 10;
            Rgb {
                r: gray,
                g: gray,
                b: gray,
            }
        }
    }
}
