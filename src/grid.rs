use alacritty_terminal::{
    Term,
    event::{Event, EventListener, WindowSize},
    grid::{Dimensions, Scroll},
    index::{Boundary, Column, Direction, Point, Side},
    selection::{Selection, SelectionRange, SelectionType},
    term::{
        Config, Osc52, RenderableCursor, TermMode, cell::Cell, color::Colors, search::RegexSearch,
        viewport_to_point,
    },
    vte::ansi::{CursorShape, CursorStyle, Processor},
};
use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
    pub cell_width: u16,
    pub cell_height: u16,
}

impl Size {
    pub fn new(cols: u16, rows: u16, cell_width: u16, cell_height: u16) -> Self {
        Self {
            cols: cols.clamp(2, 480),
            rows: rows.clamp(1, 240),
            cell_width,
            cell_height,
        }
    }
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }

    fn screen_lines(&self) -> usize {
        self.rows as usize
    }

    fn columns(&self) -> usize {
        self.cols as usize
    }
}

#[derive(Clone, Copy)]
pub struct Hit {
    pub col: usize,
    pub row: usize,
    pub side: Side,
}

pub enum Action {
    Scroll(Scroll),
    Offset(usize),
    Start(SelectionType, Hit),
    Extend(Hit),
    SelectAll,
    ClearSelection,
    Find {
        text: String,
        direction: Direction,
        restart: bool,
    },
}

pub struct Picture {
    pub size: Size,
    pub cells: Vec<Cell>,
    pub colors: Colors,
    pub cursor: RenderableCursor,
    pub mode: TermMode,
    pub offset: usize,
    pub history: usize,
    pub selection: Option<SelectionRange>,
    pub found: Option<bool>,
    pub revision: u64,
}

#[derive(Clone, Default)]
struct Replies(Arc<Mutex<Vec<Event>>>);

impl EventListener for Replies {
    fn send_event(&self, event: Event) {
        // Only the emulator's device/status reports can go back to ConPTY. Output
        // cannot open links, alter window titles or read/write the clipboard.
        if matches!(event, Event::PtyWrite(_) | Event::TextAreaSizeRequest(_)) {
            let mut events = self.0.lock().unwrap();
            if events.len() < 256 {
                events.push(event);
            }
        }
    }
}

pub struct Screen {
    size: Size,
    term: Term<Replies>,
    parser: Processor,
    replies: Replies,
    found: Option<bool>,
    revision: u64,
    dirty: bool,
}

impl Screen {
    pub fn new(size: Size, history: usize, cursor: CursorShape) -> Self {
        let config = Config {
            scrolling_history: history,
            default_cursor_style: CursorStyle {
                shape: cursor,
                blinking: false,
            },
            osc52: Osc52::Disabled,
            ..Config::default()
        };
        let replies = Replies::default();
        Self {
            size,
            term: Term::new(config, &size, replies.clone()),
            parser: Processor::new(),
            replies,
            found: None,
            revision: 0,
            dirty: true,
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.parser.advance(&mut self.term, bytes);
        self.changed()
    }

    pub fn flush_sync(&mut self, force: bool) -> Vec<u8> {
        if self
            .parser
            .sync_timeout()
            .sync_timeout()
            .is_some_and(|time| force || time <= Instant::now())
        {
            self.parser.stop_sync(&mut self.term);
            return self.changed();
        }
        Vec::new()
    }

    fn changed(&mut self) -> Vec<u8> {
        self.dirty = true;
        self.revision = self.revision.wrapping_add(1);
        let mut reply = Vec::new();
        for event in self.replies.0.lock().unwrap().drain(..) {
            let text = match event {
                Event::PtyWrite(text) => text,
                Event::TextAreaSizeRequest(format) => format(WindowSize {
                    num_cols: self.size.cols,
                    num_lines: self.size.rows,
                    cell_width: self.size.cell_width,
                    cell_height: self.size.cell_height,
                }),
                _ => continue,
            };
            reply.extend_from_slice(text.as_bytes());
        }
        reply
    }

    pub fn resize(&mut self, size: Size) {
        if self.size.cols != size.cols {
            self.found = None;
        }
        self.term.resize(size);
        self.size = size;
        self.dirty = true;
    }

    pub fn mode(&self) -> TermMode {
        *self.term.mode()
    }

    pub fn selected_text(&self) -> Option<String> {
        self.term.selection_to_string()
    }

    pub fn on_input(&mut self) {
        if self.term.selection.is_some() || self.found.is_some() {
            self.apply(Action::ClearSelection);
        }
        if self.term.grid().display_offset() != 0 {
            self.apply(Action::Scroll(Scroll::Bottom));
        }
    }

    fn point(&self, hit: Hit) -> Point {
        let pos = Point::new(
            hit.row.min(self.term.screen_lines() - 1),
            Column(hit.col.min(self.term.columns() - 1)),
        );
        viewport_to_point(self.term.grid().display_offset(), pos)
    }

    fn select(&mut self, start: Point, end: Point) {
        let mut selection = Selection::new(SelectionType::Simple, start, Side::Left);
        selection.update(end, Side::Right);
        self.term.selection = Some(selection);
    }

    pub fn apply(&mut self, action: Action) {
        self.dirty = true;
        match action {
            Action::Scroll(scroll) => self.term.scroll_display(scroll),
            Action::Offset(offset) => {
                let delta = offset.min(self.term.history_size()) as i32
                    - self.term.grid().display_offset() as i32;
                self.term.scroll_display(Scroll::Delta(delta));
            }
            Action::Start(kind, hit) => {
                self.found = None;
                self.term.selection = Some(Selection::new(kind, self.point(hit), hit.side));
            }
            Action::Extend(hit) => {
                let point = self.point(hit);
                if let Some(selection) = &mut self.term.selection {
                    selection.update(point, hit.side);
                }
            }
            Action::ClearSelection => {
                self.term.selection = None;
                self.found = None;
            }
            Action::SelectAll => {
                self.found = None;
                self.select(
                    Point::new(self.term.topmost_line(), Column(0)),
                    Point::new(self.term.bottommost_line(), self.term.last_column()),
                );
            }
            Action::Find {
                text,
                direction,
                restart,
            } => self.find(&text, direction, restart),
        }
    }

    fn find(&mut self, text: &str, direction: Direction, restart: bool) {
        let previous = self
            .term
            .selection
            .take()
            .and_then(|s| s.to_range(&self.term))
            .filter(|_| !restart && self.found == Some(true));
        if text.is_empty() {
            self.found = None;
            return;
        }
        let origin = match (previous, direction) {
            (Some(last), Direction::Left) => last.start.sub(&self.term, Boundary::None, 1),
            (Some(last), Direction::Right) => last.end.add(&self.term, Boundary::None, 1),
            (None, Direction::Left) => {
                Point::new(self.term.bottommost_line(), self.term.last_column())
            }
            (None, Direction::Right) => Point::new(self.term.topmost_line(), Column(0)),
        };
        let result = RegexSearch::new(&regex_syntax::escape(text))
            .ok()
            .and_then(|mut regex| {
                self.term
                    .search_next(&mut regex, origin, direction, direction.opposite(), None)
            });
        self.found = Some(result.is_some());
        if let Some(range) = result {
            self.term.scroll_to_point(*range.end());
            self.term.scroll_to_point(*range.start());
            self.select(*range.start(), *range.end());
        }
    }

    pub fn picture(&mut self) -> Option<Picture> {
        if !std::mem::take(&mut self.dirty) {
            return None;
        }
        let content = self.term.renderable_content();
        Some(Picture {
            size: self.size,
            cells: content
                .display_iter
                .map(|indexed| indexed.cell.clone())
                .collect(),
            colors: *content.colors,
            cursor: content.cursor,
            mode: content.mode,
            offset: content.display_offset,
            history: self.term.history_size(),
            selection: content.selection,
            found: self.found,
            revision: self.revision,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::{
        term::cell::Flags,
        vte::ansi::{Color, Rgb},
    };

    fn screen() -> Screen {
        Screen::new(Size::new(12, 3, 8, 16), 8, CursorShape::Beam)
    }

    #[test]
    fn split_utf8_and_csi_update_the_grid_in_place() {
        let mut s = screen();
        for byte in "xxxxxxxx\r\x1b[2K\x1b[38;2;9;80;230m界e\u{301}\x1b[2;4H!".as_bytes() {
            s.feed(&[*byte]);
        }
        let frame = s.picture().unwrap();
        assert_eq!(frame.cells[0].c, '界');
        assert!(frame.cells[1].flags.contains(Flags::WIDE_CHAR_SPACER));
        assert_eq!(frame.cells[2].zerowidth(), Some(&['\u{301}'][..]));
        assert_eq!(frame.cells[3].c, ' ');
        assert_eq!(frame.cells[15].c, '!');
        assert_eq!(
            frame.cells[15].fg,
            Color::Spec(Rgb {
                r: 9,
                g: 80,
                b: 230
            })
        );
        assert_eq!(s.feed(b"\x1b[6n"), b"\x1b[2;5R");
    }

    #[test]
    fn alternate_screen_restores_primary_and_osc52_is_inert() {
        let mut s = screen();
        s.feed(b"prompt\x1b[?1049h\x1b[Heditor\x1b[?1h\x1b[?2004h\x1b[?25l");
        let alt = s.picture().unwrap();
        assert_eq!(alt.cells[0].c, 'e');
        assert_eq!(alt.cursor.shape, CursorShape::Hidden);
        assert!(
            alt.mode
                .contains(TermMode::ALT_SCREEN | TermMode::BRACKETED_PASTE | TermMode::APP_CURSOR)
        );
        assert!(
            s.feed(b"\x1b]52;c;?\x07\x1b]52;c;YQ==\x07\x1b[?1049l")
                .is_empty()
        );
        assert_eq!(s.picture().unwrap().cells[0].c, 'p');
    }

    #[test]
    fn search_wraps_through_history_and_copies_reflowed_logical_lines() {
        let mut s = screen();
        s.feed(b"old a.b\r\nnot axb\r\nlong: new a.b\r\none\r\ntwo\r\nthree");
        let find = |s: &mut Screen, direction| {
            s.apply(Action::Find {
                text: "a.b".into(),
                direction,
                restart: false,
            })
        };
        find(&mut s, Direction::Left);
        let newest = s.picture().unwrap().selection.unwrap();
        assert_eq!(s.selected_text().as_deref(), Some("a.b"));
        find(&mut s, Direction::Left);
        let older = s.picture().unwrap();
        assert!(older.offset > 0);
        assert!(older.selection.unwrap().start < newest.start);
        find(&mut s, Direction::Right);
        assert_eq!(s.picture().unwrap().selection, Some(newest));
        s.resize(Size::new(20, 4, 8, 16));
        s.apply(Action::SelectAll);
        assert!(s.selected_text().unwrap().contains("long: new a.b\none"));
        s.on_input();
        assert_eq!(s.picture().unwrap().offset, 0);
        assert_eq!(s.selected_text(), None);
    }

    #[test]
    fn selection_is_relative_to_the_scrolled_viewport_and_history_is_bounded() {
        let mut s = Screen::new(Size::new(8, 2, 8, 16), 2, CursorShape::Beam);
        s.feed(b"evicted\r\noldest\r\nolder\r\nrecent\r\nnow");
        s.apply(Action::Offset(100));
        let picture = s.picture().unwrap();
        assert_eq!((picture.offset, picture.history), (2, 2));
        s.apply(Action::Start(
            SelectionType::Simple,
            Hit {
                row: 0,
                col: 0,
                side: Side::Left,
            },
        ));
        s.apply(Action::Extend(Hit {
            row: 1,
            col: 4,
            side: Side::Right,
        }));
        assert_eq!(s.selected_text().as_deref(), Some("oldest\nolder"));
        s.apply(Action::Find {
            text: "evicted".into(),
            direction: Direction::Left,
            restart: true,
        });
        assert_eq!(s.picture().unwrap().found, Some(false));
    }
}
