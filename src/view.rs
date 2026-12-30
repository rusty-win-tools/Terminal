use crate::{
    grid::{Action, Hit, Picture, Size},
    input::{self, Intent, Paste},
    session::{Client, Command},
};
use alacritty_terminal::{
    grid::Scroll,
    index::{Column, Line, Point, Side},
    selection::SelectionType,
    term::{cell::Flags, color::Colors},
    vte::ansi::{Color, CursorShape, NamedColor},
};
use pulse_ui::{
    Palette,
    egui::{
        self, Align2, Color32, Context, CursorIcon, Event, EventFilter, FontData, FontFamily,
        FontId, ImeEvent, Painter, PointerButton, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2,
        epaint::text::{FontInsert, FontPriority, InsertFontFamily},
        pos2, vec2,
    },
};
use std::{
    collections::HashMap,
    path::PathBuf,
    time::{Duration, Instant},
};

pub fn install_fonts(ctx: &Context) {
    let Some(root) = std::env::var_os("WINDIR") else {
        return;
    };
    let root = PathBuf::from(root).join("Fonts");
    let add = |file: &str, priority| {
        if let Ok(bytes) = std::fs::read(root.join(file)) {
            ctx.add_font(FontInsert::new(
                file,
                FontData::from_owned(bytes),
                vec![InsertFontFamily {
                    family: FontFamily::Monospace,
                    priority,
                }],
            ));
            true
        } else {
            false
        }
    };
    add("consola.ttf", FontPriority::Highest);
    add("seguisym.ttf", FontPriority::Lowest);
    for font in ["msyh.ttc", "msgothic.ttc", "malgun.ttf"] {
        if add(font, FontPriority::Lowest) {
            break;
        }
    }
}

pub struct Options {
    pub t: Palette,
    pub font: f32,
    pub blink: bool,
    pub live: bool,
    pub blocked: bool,
}

pub struct TerminalView {
    pub picture: Option<Picture>,
    pub focus: bool,
    requested: Size,
    last_input: Instant,
    wheel: f32,
    drag_throttle: Instant,
    thumb_grab: f32,
    preedit: String,
}

impl TerminalView {
    pub fn new(size: Size) -> Self {
        Self {
            picture: None,
            focus: true,
            requested: size,
            last_input: Instant::now(),
            wheel: 0.,
            drag_throttle: Instant::now(),
            thumb_grab: 0.,
            preedit: String::new(),
        }
    }

    pub fn show(&mut self, ui: &mut Ui, client: &Client, options: Options) -> Option<Paste> {
        let t = options.t;
        let font = FontId::monospace(options.font);
        let scale = ui.ctx().pixels_per_point();
        let align = |value: f32| (value * scale).round() / scale;
        let cell = ui.fonts_mut(|fonts| {
            vec2(
                align(fonts.glyph_width(&font, 'M')).max(1.),
                align(fonts.row_height(&font) + 2.0).max(1.),
            )
        });
        let (_, outer) = ui.allocate_space(ui.available_size());
        let mut area = outer.shrink(10.);
        area.max.x -= 10.;
        let size = Size::new(
            (area.width() / cell.x) as u16,
            (area.height() / cell.y) as u16,
            (cell.x * scale).round() as u16,
            (cell.y * scale).round() as u16,
        );
        if size != self.requested && client.send(Command::Resize(size)) {
            self.requested = size;
        }
        let id = ui.id().with("terminal grid");
        let response = ui
            .interact(area, id, Sense::click_and_drag())
            .on_hover_cursor(CursorIcon::Text);
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Other, true, "Terminal grid")
        });
        let primary = PointerButton::Primary;
        if !options.blocked
            && (self.focus || response.clicked_by(primary) || response.dragged_by(primary))
        {
            response.request_focus();
            self.focus = false;
        }
        let focused = !options.blocked && response.has_focus();
        if focused {
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    id,
                    EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: true,
                    },
                )
            });
        } else {
            self.preedit.clear();
        }
        let colors = self.picture.as_ref().map(|p| p.colors).unwrap_or_default();
        let bg = color(Color::Named(NamedColor::Background), &colors, t);
        ui.painter().rect_filled(outer, 10., bg);
        ui.painter().rect_stroke(
            outer,
            10.,
            Stroke::new(1_f32, if focused { t.accent } else { t.line }),
            StrokeKind::Inside,
        );
        if !options.blocked {
            self.pointer(ui, &response, client, area, cell);
            self.scrollbar(ui, client, area, t);
        }
        let review = if focused && ui.memory(|m| m.had_focus_last_frame(id)) {
            self.keyboard(ui, client, options.live)
        } else {
            None
        };
        let Some(frame) = &self.picture else {
            ui.painter().text(
                area.center(),
                Align2::CENTER_CENTER,
                "Opening local console…",
                font,
                t.sub,
            );
            return review;
        };
        let cursor = if !options.live || frame.cursor.shape == CursorShape::Hidden {
            CursorShape::Hidden
        } else if !focused {
            CursorShape::HollowBlock
        } else if options.blink {
            let elapsed = self.last_input.elapsed().as_millis() as u64 % 1100;
            ui.ctx()
                .request_repaint_after(Duration::from_millis(550 - elapsed % 550));
            if elapsed < 550 {
                frame.cursor.shape
            } else {
                CursorShape::Hidden
            }
        } else {
            frame.cursor.shape
        };
        let painter = ui.painter_at(area);
        let cursor_rect = draw_grid(&painter, frame, area, cell, font.clone(), t, cursor);
        if focused
            && options.live
            && let Some(cursor_rect) = cursor_rect
        {
            ui.output_mut(|output| {
                output.ime = Some(egui::output::IMEOutput {
                    rect: area,
                    cursor_rect,
                });
            });
            if !self.preedit.is_empty() {
                let galley = painter.layout_no_wrap(self.preedit.clone(), font, t.ink);
                let pos = pos2(
                    cursor_rect
                        .left()
                        .min(area.right() - galley.size().x)
                        .max(area.left()),
                    cursor_rect.top(),
                );
                painter.rect_filled(Rect::from_min_size(pos, galley.size()), 2., t.surface);
                painter.galley(pos, galley, t.ink);
            }
        }
        review
    }

    fn keyboard(&mut self, ui: &Ui, client: &Client, live: bool) -> Option<Paste> {
        let mode = self.picture.as_ref().map(|p| p.mode).unwrap_or_default();
        let intents = ui.input(|input| {
            input
                .events
                .iter()
                .filter_map(|event| {
                    match event {
                        Event::Ime(ImeEvent::Preedit(text)) => self.preedit.clone_from(text),
                        Event::Ime(ImeEvent::Disabled | ImeEvent::Commit(_)) => {
                            self.preedit.clear()
                        }
                        _ => {}
                    }
                    input::translate(event, input.modifiers, mode)
                })
                .collect::<Vec<_>>()
        });
        for intent in intents {
            self.last_input = Instant::now();
            let command = match intent {
                Intent::Scroll(scroll) => Command::View(Action::Scroll(scroll)),
                Intent::Copy { interrupt_if_empty } => Command::Copy {
                    interrupt_if_empty: live && interrupt_if_empty,
                },
                Intent::Notice(message) => {
                    client.output.notice.post(message.into());
                    continue;
                }
                _ if !live => {
                    client
                        .output
                        .notice
                        .post("This shell isn't running.".into());
                    break;
                }
                Intent::Paste(paste) => Command::Paste(paste),
                Intent::Review(paste) => return Some(paste),
                Intent::Write(bytes) => Command::Input(bytes),
            };
            client.send(command);
        }
        None
    }

    fn pointer(
        &mut self,
        ui: &Ui,
        response: &egui::Response,
        client: &Client,
        area: Rect,
        cell: Vec2,
    ) {
        let send = |action| client.send(Command::View(action));
        let hit = |pos: Pos2| {
            let col = ((pos.x - area.left()) / cell.x).max(0.);
            Hit {
                col: col as usize,
                row: ((pos.y - area.top()) / cell.y) as usize,
                side: if col.fract() < 0.5 {
                    Side::Left
                } else {
                    Side::Right
                },
            }
        };
        if response.hovered() {
            self.wheel += ui.input(|input| input.smooth_scroll_delta.y) / cell.y;
            let lines = self.wheel.trunc() as i32;
            if lines != 0 {
                send(Action::Scroll(Scroll::Delta(lines)));
                self.wheel -= lines as f32;
            }
        }
        let primary = PointerButton::Primary;
        if response.clicked_by(primary)
            && let Some(pos) = response.interact_pointer_pos()
        {
            if response.triple_clicked() {
                send(Action::Start(SelectionType::Lines, hit(pos)));
            } else if response.double_clicked() {
                send(Action::Start(SelectionType::Semantic, hit(pos)));
            } else {
                send(Action::ClearSelection);
            }
        }
        if response.drag_started_by(primary)
            && let Some(origin) = ui.input(|i| i.pointer.press_origin())
        {
            let kind = if ui.input(|i| i.modifiers.alt) {
                SelectionType::Block
            } else {
                SelectionType::Simple
            };
            send(Action::Start(kind, hit(origin)));
        }
        if (response.dragged_by(primary) || response.drag_stopped_by(primary))
            && let Some(pos) = response.interact_pointer_pos()
        {
            let outside = pos.y < area.top() || pos.y > area.bottom();
            let tick = outside && self.drag_throttle.elapsed() >= Duration::from_millis(35);
            if tick {
                send(Action::Scroll(Scroll::Delta(if pos.y < area.top() {
                    1
                } else {
                    -1
                })));
                self.drag_throttle = Instant::now();
            }
            if outside {
                ui.ctx().request_repaint_after(Duration::from_millis(35));
            }
            if tick
                || response.drag_started()
                || response.drag_stopped()
                || response.drag_delta() != Vec2::ZERO
            {
                send(Action::Extend(hit(pos)));
            }
        }
    }

    fn scrollbar(&mut self, ui: &Ui, client: &Client, area: Rect, t: Palette) {
        let Some(frame) = &self.picture else { return };
        if frame.history == 0 || area.height() <= 30. {
            return;
        }
        let track = Rect::from_min_size(area.right_top() + vec2(3., 0.), vec2(12., area.height()));
        let response = ui.interact(track, ui.id().with("scrollback"), Sense::click_and_drag());
        let rows = frame.size.rows as f32;
        let height = (track.height() * rows / (rows + frame.history as f32)).max(28.);
        let travel = track.height() - height;
        let top = travel * (1. - frame.offset as f32 / frame.history as f32);
        let thumb = Rect::from_min_size(track.min + vec2(0., top), vec2(track.width(), height));
        let hot = response.hovered() || response.dragged();
        ui.painter().rect_filled(
            thumb.shrink2(vec2(if hot { 2. } else { 3.5 }, 0.)),
            4.,
            if hot { t.accent } else { t.sub },
        );
        if response.drag_started() {
            self.thumb_grab = ui
                .input(|i| i.pointer.press_origin())
                .filter(|p| thumb.contains(*p))
                .map_or(height / 2., |p| p.y - thumb.top());
        }
        if (response.clicked() || response.dragged() && response.drag_delta() != Vec2::ZERO)
            && let Some(pos) = response.interact_pointer_pos()
        {
            let grab = if response.clicked() {
                height / 2.
            } else {
                self.thumb_grab
            };
            let fraction = ((pos.y - track.top() - grab) / travel).clamp(0., 1.);
            client.send(Command::View(Action::Offset(
                ((1. - fraction) * frame.history as f32).round() as usize,
            )));
            self.focus = true;
        }
    }
}

fn color(value: Color, colors: &Colors, t: Palette) -> Color32 {
    let index = match value {
        Color::Spec(rgb) => return Color32::from_rgb(rgb.r, rgb.g, rgb.b),
        Color::Named(named) => named as usize,
        Color::Indexed(index) => index as usize,
    };
    if let Some(rgb) = colors[index] {
        return Color32::from_rgb(rgb.r, rgb.g, rgb.b);
    }
    const DARK: [u32; 16] = [
        0x080b10, 0xf87a89, 0x6adc9c, 0xf3ca72, 0x74a9ff, 0xce9aff, 0x55dada, 0xd1dbe8, 0x8091a9,
        0xff9fae, 0x9df5b4, 0xffe89a, 0x9fcaff, 0xe4baff, 0x90ffff, 0xffffff,
    ];
    const LIGHT: [u32; 16] = [
        0x111620, 0xac263e, 0x116836, 0x885200, 0x174eaf, 0x74279a, 0x006778, 0x5b6479, 0x626d80,
        0xd12748, 0x138244, 0xaf6500, 0x1366cb, 0x9536c5, 0x007e93, 0x747f91,
    ];
    match index {
        0..=15 => {
            let rgb = if t.base.r() < 128 {
                DARK[index]
            } else {
                LIGHT[index]
            };
            Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
        }
        16..=231 => {
            let i = index - 16;
            let channel = |n: usize| [0, 95, 135, 175, 215, 255][n % 6];
            Color32::from_rgb(channel(i / 36), channel(i / 6), channel(i))
        }
        232..=255 => Color32::from_gray(8 + (index - 232) as u8 * 10),
        257 => t.panel,
        258 => t.accent,
        259..=266 => {
            color(Color::Indexed((index - 259) as u8), colors, t).lerp_to_gamma(t.panel, 0.4)
        }
        268 => t.sub,
        _ => t.ink,
    }
}

fn draw_grid(
    painter: &Painter,
    frame: &Picture,
    area: Rect,
    cell_size: Vec2,
    font: FontId,
    t: Palette,
    cursor: CursorShape,
) -> Option<Rect> {
    let mut glyphs = HashMap::new();
    let resolve = |c| color(c, &frame.colors, t);
    let background = resolve(Color::Named(NamedColor::Background));
    let caret = resolve(Color::Named(NamedColor::Cursor));
    let mut cursor_rect = None;
    for (index, cell) in frame.cells.iter().enumerate() {
        let col = index % frame.size.cols as usize;
        let row = index / frame.size.cols as usize;
        let point = Point::new(Line(row as i32 - frame.offset as i32), Column(col));
        let flags = cell.flags;
        if flags.contains(Flags::WIDE_CHAR_SPACER) {
            continue;
        }
        let wide = flags.contains(Flags::WIDE_CHAR);
        let pos = area.min + cell_size * vec2(col as f32, row as f32);
        let rect = Rect::from_min_size(pos, vec2(if wide { 2. } else { 1. }, 1.) * cell_size);
        if !rect.intersects(area) {
            continue;
        }
        let mut fg = resolve(cell.fg);
        let mut bg = resolve(cell.bg);
        if flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if flags.contains(Flags::DIM) {
            fg = fg.lerp_to_gamma(bg, 0.4);
        }
        if frame.selection.is_some_and(|s| {
            s.contains(point) || wide && s.contains(Point::new(point.line, Column(col + 1)))
        }) {
            let highlight = if frame.found == Some(true) {
                t.warning
            } else {
                t.accent
            };
            bg = t.panel.lerp_to_gamma(highlight, 0.42);
            fg = t.ink;
        }
        let at_cursor = point == frame.cursor.point;
        if at_cursor {
            cursor_rect = Some(rect);
            if cursor == CursorShape::Block {
                bg = caret;
                fg = t.contrast;
            }
        }
        if bg != background {
            painter.rect_filled(rect, 0., bg);
        }
        if !flags.contains(Flags::HIDDEN) {
            if !matches!(cell.c, ' ' | '\t') {
                let make = |text| {
                    let mut job = egui::text::LayoutJob::simple_singleline(
                        text,
                        font.clone(),
                        Color32::PLACEHOLDER,
                    );
                    job.sections[0].format.italics = flags.contains(Flags::ITALIC);
                    painter.layout_job(job)
                };
                let glyph = if let Some(marks) = cell.zerowidth().filter(|s| !s.is_empty()) {
                    make(
                        std::iter::once(cell.c)
                            .chain(marks.iter().copied().take(16))
                            .collect(),
                    )
                } else {
                    glyphs
                        .entry((cell.c, flags.contains(Flags::ITALIC)))
                        .or_insert_with(|| make(cell.c.to_string()))
                        .clone()
                };
                let origin = rect.center() - glyph.size() / 2.;
                if flags.contains(Flags::BOLD) {
                    painter.galley(origin + vec2(0.65, 0.), glyph.clone(), fg);
                }
                painter.galley(origin, glyph, fg);
            }
            if flags.intersects(Flags::ALL_UNDERLINES) {
                let ink = cell.underline_color().map_or(fg, resolve);
                painter.hline(rect.x_range(), rect.bottom() - 1.5, Stroke::new(1_f32, ink));
                if flags.contains(Flags::DOUBLE_UNDERLINE) {
                    painter.hline(rect.x_range(), rect.bottom() - 3.5, Stroke::new(1_f32, ink));
                }
            }
            if flags.contains(Flags::STRIKEOUT) {
                painter.hline(rect.x_range(), rect.center().y, Stroke::new(1_f32, fg));
            }
        }
        if at_cursor {
            match cursor {
                CursorShape::Beam => {
                    painter.vline(rect.left() + 1., rect.y_range(), Stroke::new(2_f32, caret));
                }
                CursorShape::Underline => {
                    painter.hline(
                        rect.x_range(),
                        rect.bottom() - 1.5,
                        Stroke::new(2_f32, caret),
                    );
                }
                CursorShape::HollowBlock => {
                    painter.rect_stroke(rect, 0., Stroke::new(1_f32, caret), StrokeKind::Inside);
                }
                _ => {}
            }
        }
    }
    cursor_rect
}
