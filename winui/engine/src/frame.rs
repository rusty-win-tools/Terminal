use crate::grid::Picture;
use alacritty_terminal::{
    index::{Column, Line, Point},
    term::{TermMode, cell::Flags, color::Colors},
    vte::ansi::{Color, CursorShape, NamedColor},
};
use serde::Serialize;
use serde_json::{Value, json};

struct Palette {
    ink: u32,
    background: u32,
    cursor: u32,
    selection: u32,
    search: u32,
    ansi: [u32; 16],
}

const DARK: Palette = Palette {
    ink: 0xdbe6f4,
    background: 0x101620,
    cursor: 0xccafff,
    selection: 0x59427a,
    search: 0x705626,
    ansi: [
        0x080b10, 0xf87a89, 0x6adc9c, 0xf3ca72, 0x74a9ff, 0xce9aff, 0x55dada, 0xd1dbe8, 0x8091a9,
        0xff9fae, 0x9df5b4, 0xffe89a, 0x9fcaff, 0xe4baff, 0x90ffff, 0xffffff,
    ],
};
const LIGHT: Palette = Palette {
    ink: 0x162034,
    background: 0xf8f9fc,
    cursor: 0x673ca9,
    selection: 0xddcef8,
    search: 0xf7dca5,
    ansi: [
        0x111620, 0xac263e, 0x116836, 0x885200, 0x174eaf, 0x74279a, 0x006778, 0x5b6479, 0x626d80,
        0xd12748, 0x138244, 0xaf6500, 0x1366cb, 0x9536c5, 0x007e93, 0x747f91,
    ],
};

fn rgb(r: u8, g: u8, b: u8) -> u32 {
    u32::from_be_bytes([0, r, g, b])
}

fn dim(fg: u32, bg: u32) -> u32 {
    let channel = |shift: u8| ((((fg >> shift) & 255) * 3 + ((bg >> shift) & 255) * 2) / 5) as u8;
    rgb(channel(16), channel(8), channel(0))
}

fn resolve(value: Color, colors: &Colors, palette: &Palette) -> u32 {
    let index = match value {
        Color::Spec(c) => return rgb(c.r, c.g, c.b),
        Color::Named(c) => c as usize,
        Color::Indexed(c) => usize::from(c),
    };
    if let Some(c) = colors[index] {
        return rgb(c.r, c.g, c.b);
    }
    match index {
        0..=15 => palette.ansi[index],
        16..=231 => {
            let n = index - 16;
            let channel = |i: usize| [0, 95, 135, 175, 215, 255][i % 6];
            rgb(channel(n / 36), channel(n / 6), channel(n))
        }
        232..=255 => (8 + (index - 232) as u32 * 10) * 0x010101,
        257 => palette.background,
        258 => palette.cursor,
        259..=266 => dim(palette.ansi[index - 259], palette.background),
        268 => palette.ansi[8],
        _ => palette.ink,
    }
}

#[derive(Serialize)]
struct Span {
    x: usize,
    y: usize,
    width: usize,
    fg: u32,
    bg: u32,
    style: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    underline: Option<u32>,
    text: String,
}

pub fn render(frame: &Picture, light: bool) -> Value {
    let cols = usize::from(frame.size.cols);
    let palette = if light { &LIGHT } else { &DARK };
    let color = |value| resolve(value, &frame.colors, palette);
    let background = color(Color::Named(NamedColor::Background));
    let caret = color(Color::Named(NamedColor::Cursor));
    let mut spans: Vec<Span> = Vec::new();
    let mut cursor = Value::Null;
    let mut join = false;
    for (index, cell) in frame.cells.iter().enumerate() {
        let x = index % cols;
        let y = index / cols;
        let point = Point::new(Line(y as i32 - frame.offset as i32), Column(x));
        let flags = cell.flags;
        if flags.contains(Flags::WIDE_CHAR_SPACER) {
            continue;
        }
        let wide = flags.contains(Flags::WIDE_CHAR);
        let width = if wide { 2 } else { 1 };
        if point == frame.cursor.point && frame.cursor.shape != CursorShape::Hidden {
            let shape = match frame.cursor.shape {
                CursorShape::Beam => "Bar",
                CursorShape::Underline => "Underline",
                _ => "Block",
            };
            cursor = json!({"x":x,"y":y,"width":width,"shape":shape,"color":caret});
        }
        let mut fg = color(cell.fg);
        let mut bg = color(cell.bg);
        if flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if flags.contains(Flags::DIM) {
            fg = dim(fg, bg);
        }
        if frame.selection.is_some_and(|s| {
            s.contains(point) || wide && s.contains(Point::new(point.line, Column(x + 1)))
        }) {
            bg = if frame.found == Some(true) {
                palette.search
            } else {
                palette.selection
            };
            fg = palette.ink;
        }
        let hidden = flags.contains(Flags::HIDDEN);
        let ch = if hidden || cell.c.is_control() {
            ' '
        } else {
            cell.c
        };
        let style = if hidden {
            0
        } else {
            u8::from(flags.contains(Flags::BOLD))
                | u8::from(flags.contains(Flags::ITALIC)) << 1
                | u8::from(flags.intersects(Flags::ALL_UNDERLINES)) << 2
                | u8::from(flags.contains(Flags::STRIKEOUT)) << 3
                | u8::from(flags.contains(Flags::DOUBLE_UNDERLINE)) << 4
        };
        let underline = (style & 4 != 0).then(|| cell.underline_color().map_or(fg, color));
        let marks = cell.zerowidth().filter(|s| !hidden && !s.is_empty());
        let simple = !wide && ch.is_ascii() && marks.is_none();
        if join
            && simple
            && let Some(last) = spans.last_mut()
            && last.y == y
            && last.x + last.width == x
            && (last.fg, last.bg, last.style, last.underline) == (fg, bg, style, underline)
        {
            last.width += 1;
            last.text.push(ch);
            continue;
        }
        // A wide glyph or combining sequence gets its own position so fallback
        // fonts cannot shift subsequent cell coordinates.
        join = simple;
        let mut text = ch.to_string();
        if let Some(marks) = marks {
            text.extend(marks.iter().copied().take(16));
        }
        spans.push(Span {
            x,
            y,
            width,
            fg,
            bg,
            style,
            underline,
            text,
        });
    }
    spans.retain_mut(|span| {
        if span.bg == background && span.style & 12 == 0 {
            span.text.truncate(span.text.trim_end_matches(' ').len());
        }
        !span.text.is_empty()
    });
    json!({
        "cols":frame.size.cols, "rows":frame.size.rows, "background":background,
        "cursor":cursor, "spans":spans, "history":frame.history, "offset":frame.offset,
        "found":frame.found, "alternate":frame.mode.contains(TermMode::ALT_SCREEN)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::{Action, Screen, Size};
    use alacritty_terminal::index::Direction;

    #[test]
    fn styled_cells_wide_characters_and_literal_search_survive_the_bridge() {
        let mut screen = Screen::new(Size::new(20, 4, 8, 16), 500, CursorShape::Beam);
        screen.feed("\x1b[38;2;15;128;64mHi界e\u{301}\x1b[0m a.b".as_bytes());
        let frame = render(&screen.picture().unwrap(), false);
        assert_eq!(frame["spans"][0]["text"], "Hi");
        assert_eq!(frame["spans"][0]["fg"], 0x0f8040);
        assert_eq!(frame["spans"][1]["width"], 2);
        assert_eq!(frame["spans"][2]["x"], 4);
        assert_eq!(frame["spans"][2]["text"], "e\u{301}");
        screen.apply(Action::Find {
            text: "a.b".into(),
            direction: Direction::Right,
            restart: true,
        });
        let frame = render(&screen.picture().unwrap(), false);
        assert_eq!(frame["found"], true);
        assert!(
            frame["spans"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["text"] == "a.b" && s["bg"] != frame["background"])
        );
    }

    #[test]
    fn theme_changes_preserve_explicit_ink_and_distinct_underline_colors() {
        let mut screen = Screen::new(Size::new(16, 2, 8, 16), 500, CursorShape::Beam);
        screen.feed(b"X\x1b[31mR\x1b[38;2;5;6;7;4:2;58:2::1:2:3mA\x1b[58:2::7:8:9mB");
        let picture = screen.picture().unwrap();
        let dark = render(&picture, false);
        let light = render(&picture, true);
        assert_ne!(dark["background"], light["background"]);
        for i in 0..2 {
            assert_ne!(dark["spans"][i]["fg"], light["spans"][i]["fg"]);
        }
        for frame in [dark, light] {
            let spans = &frame["spans"];
            assert_eq!(spans[2]["fg"], 0x050607);
            assert_eq!(spans[2]["underline"], 0x010203);
            assert_eq!(spans[3]["underline"], 0x070809);
            assert_ne!(spans[2]["style"].as_u64().unwrap() & 16, 0);
        }
    }
}
