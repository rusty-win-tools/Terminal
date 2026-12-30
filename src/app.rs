use crate::{
    grid::{Action, Size},
    input::Paste,
    pty::{self, Installed, Profile},
    session::{Client, Command, Status},
    view::{self, TerminalView},
};
use alacritty_terminal::{grid::Scroll, index::Direction, vte::ansi::CursorShape};
use pulse_ui::{
    self as ui, Latest, Palette, Shell, eframe,
    egui::{
        self, Align, Align2, Button, CentralPanel, Context, CursorIcon, FontId, Frame, Key, Label,
        Layout, Margin, Modifiers, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextEdit,
        Ui, ViewportCommand, pos2, vec2,
    },
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::PathBuf,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

const TERMINALS: usize = 0;
const NEW_TAB: usize = 1;
const PREFERENCES: usize = 2;
const MAX_TABS: usize = 8;
const PREFERENCES_FILE: &str = "preferences.json";

#[derive(Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize)]
enum Cursor {
    #[default]
    Bar,
    Block,
    Underline,
}

impl Cursor {
    fn shape(self) -> CursorShape {
        match self {
            Self::Bar => CursorShape::Beam,
            Self::Block => CursorShape::Block,
            Self::Underline => CursorShape::Underline,
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    profile: Profile,
    font_size: u8,
    scrollback: usize,
    cursor: Cursor,
    blink: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            profile: Profile::Cmd,
            font_size: 16,
            scrollback: 2000,
            cursor: Cursor::Bar,
            blink: true,
        }
    }
}

impl Settings {
    fn load(shell: &mut Shell) -> Self {
        match fs::read(shell.dir.join(PREFERENCES_FILE)) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Ok(bytes) => {
                if let Ok(mut value) = serde_json::from_slice::<Self>(&bytes) {
                    value.font_size = value.font_size.clamp(12, 26);
                    value.scrollback = value.scrollback.clamp(500, 5000);
                    return value;
                }
            }
            Err(_) => {}
        }
        shell.notice("Could not read preferences. Using defaults.");
        Self::default()
    }

    fn save(self, shell: &mut Shell) {
        let result = serde_json::to_vec(&self)
            .map_err(std::io::Error::other)
            .and_then(|bytes| ui::save(&shell.dir.join(PREFERENCES_FILE), bytes));
        if let Err(error) = result {
            shell.notice(format!("Preferences not saved: {error}"));
        }
    }
}

#[derive(Default)]
struct Find {
    text: String,
    focus: bool,
    pending: Option<Instant>,
}

struct Tab {
    id: u64,
    shell: Installed,
    directory: PathBuf,
    client: Client,
    view: TerminalView,
    status: Status,
    find: Option<Find>,
    unread: bool,
}

impl Tab {
    fn closing(&self) -> bool {
        matches!(self.status, Status::Closing)
    }

    fn stop(&mut self) {
        self.status = Status::Closing;
        self.client.stop();
    }

    fn find(&mut self) {
        self.find.get_or_insert_default().focus = true;
        self.view.focus = false;
    }

    fn poll(&mut self, ctx: &Context, shell: &mut Shell, visible: bool) {
        if self.closing() {
            ctx.request_repaint_after(Duration::from_millis(40));
            return;
        }
        self.client.visible(visible);
        let output = &self.client.output;
        if let Some(status) = output.status.take() {
            self.status = status;
        } else if self.client.finished() && self.status.live() {
            self.status = Status::Failed("The terminal worker stopped unexpectedly.".into());
        }
        if let Some(frame) = output.picture.take() {
            if !visible
                && self
                    .view
                    .picture
                    .as_ref()
                    .is_none_or(|old| old.revision != frame.revision)
            {
                self.unread = true;
            }
            self.view.picture = Some(frame);
        }
        if visible {
            self.unread = false;
        }
        if let Some(text) = output.clipboard.take() {
            ctx.copy_text(text);
            shell.notice("Selection copied.");
        }
        if let Some(message) = output.notice.take() {
            shell.notice(message);
        }
    }
}

enum Dialog {
    Close(u64),
    CloseAll,
    Review(u64, Paste),
}

pub struct App {
    shell: Shell,
    settings: Settings,
    page: usize,
    programs: Vec<Installed>,
    discovery: Option<Arc<Latest<Vec<Installed>>>>,
    picker: Option<Arc<Latest<Option<PathBuf>>>>,
    home: PathBuf,
    directory: PathBuf,
    tabs: Vec<Tab>,
    active: usize,
    next_id: u64,
    dialog: Option<Dialog>,
    quitting: bool,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, mut shell: Shell) -> Self {
        let ctx = &cc.egui_ctx;
        ctx.options_mut(|options| options.zoom_with_keyboard = false);
        view::install_fonts(ctx);
        let home = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .filter(|path| pty::local_drive(path))
            .unwrap_or_else(|| PathBuf::from(r"C:\"));
        let mut app = Self {
            settings: Settings::load(&mut shell),
            shell,
            page: NEW_TAB,
            programs: Vec::new(),
            discovery: None,
            picker: None,
            directory: home.clone(),
            home,
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
            dialog: None,
            quitting: false,
        };
        app.discover(ctx);
        app
    }

    fn discover(&mut self, ctx: &Context) {
        let result = Latest::new(ctx);
        let send = result.clone();
        match thread::Builder::new()
            .name("Local shells".into())
            .spawn(move || {
                send.post(
                    Profile::ALL
                        .into_iter()
                        .filter_map(Profile::installed)
                        .collect(),
                );
            }) {
            Ok(_) => self.discovery = Some(result),
            Err(error) => self
                .shell
                .notice(format!("Cannot check installed shells: {error}")),
        }
    }

    fn browse(&mut self, ctx: &Context) {
        let result = Latest::new(ctx);
        let send = result.clone();
        let directory = self.directory.clone();
        match thread::Builder::new()
            .name("Choose folder".into())
            .spawn(move || {
                let mut dialog = rfd::FileDialog::new().set_title("Choose a local starting folder");
                if pty::local_drive(&directory) && directory.is_dir() {
                    dialog = dialog.set_directory(directory);
                }
                send.post(dialog.pick_folder());
            }) {
            Ok(_) => self.picker = Some(result),
            Err(error) => self
                .shell
                .notice(format!("Cannot open folder picker: {error}")),
        }
    }

    fn folder(&mut self, path: PathBuf) {
        if pty::local_drive(&path) && path.is_dir() {
            self.directory = path;
            self.page = NEW_TAB;
        } else {
            self.shell.notice("Choose a folder on a local drive.");
        }
    }

    fn activate(&mut self, index: usize) {
        if index != self.active
            && let Some(previous) = self.tabs.get(self.active)
        {
            previous.client.visible(false);
        }
        self.active = index;
        self.page = TERMINALS;
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.client.visible(true);
            tab.view.focus = true;
            tab.unread = false;
        }
    }

    fn open(&mut self, ctx: &Context, profile: Profile) {
        let Some(program) = self.programs.iter().find(|p| p.profile == profile).cloned() else {
            self.page = NEW_TAB;
            self.shell
                .notice("This shell isn't available. Refresh or choose another shell.");
            return;
        };
        self.start(ctx, program, self.directory.clone());
    }

    fn start(&mut self, ctx: &Context, program: Installed, directory: PathBuf) {
        if self.tabs.len() >= MAX_TABS {
            self.shell
                .notice("Eight tabs are open. Close a tab before opening another.");
            return;
        }
        let size = self
            .tabs
            .get(self.active)
            .and_then(|tab| tab.view.picture.as_ref())
            .map_or(Size::new(96, 25, 9, 20), |frame| frame.size);
        let result = Client::start(
            ctx,
            program.launch(directory.clone()),
            size,
            self.settings.scrollback,
            self.settings.cursor.shape(),
        );
        let client = match result {
            Ok(client) => client,
            Err(error) => {
                self.shell
                    .notice(format!("Cannot start terminal worker: {error}"));
                return;
            }
        };
        self.tabs.push(Tab {
            id: self.next_id,
            shell: program,
            directory,
            client,
            view: TerminalView::new(size),
            status: Status::Starting,
            find: None,
            unread: false,
        });
        self.next_id += 1;
        self.activate(self.tabs.len() - 1);
        ctx.request_repaint();
    }

    fn remove(&mut self, index: usize) {
        self.tabs.remove(index);
        if self.active > index || self.active == self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.view.focus = true;
        } else if self.page == TERMINALS {
            self.page = NEW_TAB;
        }
    }

    fn request_close(&mut self, index: usize) {
        let tab = &self.tabs[index];
        if tab.status.live() {
            self.dialog = Some(Dialog::Close(tab.id));
        } else if !tab.closing() {
            self.remove(index);
        }
    }

    fn poll(&mut self, ctx: &Context) {
        if let Some(programs) = self.discovery.as_ref().and_then(|slot| slot.take()) {
            self.programs = programs;
            self.discovery = None;
        }
        if let Some(result) = self.picker.as_ref().and_then(|slot| slot.take()) {
            self.picker = None;
            if let Some(path) = result {
                self.folder(path);
            }
        }
        for index in (0..self.tabs.len()).rev() {
            let tab = &mut self.tabs[index];
            tab.poll(
                ctx,
                &mut self.shell,
                self.page == TERMINALS && self.active == index,
            );
            if tab.closing() && tab.client.finished() {
                self.remove(index);
            }
        }
        if ctx.input(|i| i.viewport().close_requested())
            && self
                .tabs
                .iter()
                .any(|tab| tab.status.live() || tab.closing())
        {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            if self.tabs.iter().any(|tab| tab.status.live()) {
                self.dialog = Some(Dialog::CloseAll);
            } else {
                self.quitting = true;
                for tab in &mut self.tabs {
                    tab.stop();
                }
            }
        }
    }

    fn shortcuts(&mut self, ctx: &Context) {
        let key = |modifiers, key| ctx.input_mut(|input| input.consume_key(modifiers, key));
        let ctrl = Modifiers::CTRL;
        let shift_ctrl = ctrl | Modifiers::SHIFT;
        let quick_tab = ctx.input_mut(|input| {
            let open = input.events.iter().any(|event| {
                matches!(event, egui::Event::Key {
                key: Key::T, pressed: true, repeat: false, modifiers, ..
            } if modifiers.matches_exact(shift_ctrl))
            });
            input.consume_key(shift_ctrl, Key::T);
            open
        });
        if key(shift_ctrl, Key::N) {
            self.page = NEW_TAB;
        } else if quick_tab {
            self.open(ctx, self.settings.profile);
        } else if key(ctrl, Key::Comma) {
            self.page = PREFERENCES;
        } else if !self.tabs.is_empty() {
            let count = self.tabs.len();
            if key(shift_ctrl, Key::Tab) {
                self.activate((self.active + count - 1) % count);
            } else if key(ctrl, Key::Tab) {
                self.activate((self.active + 1) % count);
            } else if self.page == TERMINALS {
                if key(shift_ctrl, Key::W) {
                    self.request_close(self.active);
                } else if key(shift_ctrl, Key::F) {
                    self.tabs[self.active].find();
                } else if key(shift_ctrl, Key::A) {
                    let tab = &mut self.tabs[self.active];
                    tab.client.send(Command::View(Action::SelectAll));
                    tab.view.focus = true;
                } else if key(ctrl, Key::Plus) || key(ctrl, Key::Equals) {
                    self.settings.font_size = (self.settings.font_size + 1).min(26);
                } else if key(ctrl, Key::Minus) {
                    self.settings.font_size = (self.settings.font_size - 1).max(12);
                } else if key(ctrl, Key::Num0) {
                    self.settings.font_size = Settings::default().font_size;
                }
            } else if key(Modifiers::NONE, Key::Escape) {
                self.activate(self.active);
            }
        }
    }

    fn launcher(&mut self, ui: &mut Ui) {
        let t = self.shell.t;
        ui::header(ui, "New tab", |ui| {
            if !self.tabs.is_empty() && ui.button("Back to terminals").clicked() {
                self.activate(self.active);
            }
            if self.discovery.is_none()
                && ui::glyph_button(ui, "\u{e72c}", "Refresh installed shells").clicked()
            {
                self.discover(ui.ctx());
            }
        });
        ui::panel(ui, t, |ui| {
            ui.horizontal(|ui| {
                ui.label(ui::section("Starting folder"));
                ui.label(ui::small(t, "New tabs only  ·  not saved"));
            });
            ui.horizontal(|ui| {
                let mut path = self.directory.to_string_lossy().into_owned();
                let field = ui.add(
                    TextEdit::singleline(&mut path)
                        .hint_text("Enter or drop a local folder")
                        .desired_width((ui.available_width() - 180.).max(120.))
                        .margin(Margin::symmetric(9, 8)),
                );
                if field.changed() {
                    self.directory = PathBuf::from(path);
                }
                if ui::glyph_button(ui, "\u{e80f}", "Use home folder").clicked() {
                    self.directory.clone_from(&self.home);
                }
                if ui
                    .add_enabled(self.picker.is_none(), Button::new("Browse…"))
                    .clicked()
                {
                    self.browse(ui.ctx());
                }
            });
        });
        ui.add_space(3.);
        ui.horizontal(|ui| {
            ui.label(ui::section("Local shells"));
            if self.discovery.is_some() || self.picker.is_some() {
                ui.spinner();
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(ui::small(
                    t,
                    format!("{} / {MAX_TABS} tabs", self.tabs.len()),
                ));
            });
        });
        for profile in Profile::ALL {
            let program = self.programs.iter().find(|p| p.profile == profile);
            let available =
                program.is_some() && self.picker.is_none() && self.tabs.len() < MAX_TABS;
            let path = program.map(|p| p.path.display().to_string());
            let detail = if self.discovery.is_some() {
                "Checking local installation…"
            } else if program.is_none() {
                "Not found on this PC"
            } else if self.tabs.len() == MAX_TABS {
                "Close a tab to open another"
            } else {
                match profile {
                    Profile::Cmd => "cmd.exe   ·   AutoRun disabled",
                    Profile::WindowsPowerShell => "powershell.exe   ·   No profile",
                    Profile::Pwsh => "pwsh.exe   ·   No profile",
                }
            };
            let clicked = ui
                .add_enabled_ui(available, |ui| {
                    let (rect, response) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 68.), Sense::click());
                    response.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::WidgetType::Button,
                            available,
                            profile.name(),
                        )
                    });
                    let painter = ui.painter();
                    let hot = response.hovered() || response.has_focus();
                    painter.rect_filled(rect, 10., if hot { t.hover } else { t.panel });
                    painter.rect_stroke(
                        rect,
                        10.,
                        Stroke::new(1_f32, if hot { t.accent } else { t.line }),
                        StrokeKind::Inside,
                    );
                    let tile = Rect::from_center_size(
                        pos2(rect.left() + 35., rect.center().y),
                        vec2(40., 40.),
                    );
                    painter.rect_filled(tile, 8., t.surface);
                    let ink = match profile {
                        Profile::Cmd => t.accent,
                        Profile::WindowsPowerShell => t.series[2],
                        Profile::Pwsh => t.series[1],
                    };
                    painter.text(
                        tile.center(),
                        Align2::CENTER_CENTER,
                        ">_",
                        FontId::monospace(21.),
                        ink,
                    );
                    painter.text(
                        rect.left_center() + vec2(68., -10.),
                        Align2::LEFT_CENTER,
                        profile.name(),
                        ui::bold(16.),
                        t.ink,
                    );
                    painter.text(
                        rect.left_center() + vec2(68., 11.),
                        Align2::LEFT_CENTER,
                        detail,
                        FontId::proportional(13.),
                        t.sub,
                    );
                    if profile == self.settings.profile {
                        painter.text(
                            rect.right_center() - vec2(48., 0.),
                            Align2::RIGHT_CENTER,
                            "Default    Ctrl+Shift+T",
                            ui::bold(13.),
                            t.accent,
                        );
                    }
                    if available {
                        painter.text(
                            rect.right_center() - vec2(22., 0.),
                            Align2::CENTER_CENTER,
                            "\u{e76c}",
                            ui::symbol(14.),
                            t.sub,
                        );
                    }
                    response
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text(path.unwrap_or_default())
                        .clicked()
                })
                .inner;
            if clicked {
                self.open(ui.ctx(), profile);
            }
        }
        ui.label(ui::small(t, "Drop a folder to change the starting location. Opening a tab never runs its path as a command."));
    }

    fn preferences(&mut self, ui: &mut Ui) {
        let t = self.shell.t;
        ui::header(ui, "Preferences", |ui| {
            if ui.button("Reset defaults").clicked() {
                self.settings = Settings::default();
            }
        });
        ui::panel(ui, t, |ui| {
            ui.label(ui::section("New tabs"));
            ui.horizontal_wrapped(|ui| {
                for profile in Profile::ALL {
                    let installed = self.programs.iter().any(|p| p.profile == profile);
                    ui.add_enabled_ui(installed, |ui| {
                        ui.radio_value(&mut self.settings.profile, profile, profile.name());
                    });
                }
            });
            ui.label(ui::small(
                t,
                "Ctrl+Shift+T opens the default shell in the starting folder.",
            ));
            ui.horizontal(|ui| {
                ui.label("Scrollback per tab");
                egui::ComboBox::from_id_salt("history")
                    .selected_text(format!("{} lines", self.settings.scrollback))
                    .show_ui(ui, |ui| {
                        for value in [500, 1000, 2000, 5000] {
                            ui.selectable_value(
                                &mut self.settings.scrollback,
                                value,
                                format!("{value} lines"),
                            );
                        }
                    });
            });
            ui.horizontal(|ui| {
                ui.label("Cursor");
                ui.selectable_value(&mut self.settings.cursor, Cursor::Bar, "Bar");
                ui.selectable_value(&mut self.settings.cursor, Cursor::Block, "Block");
                ui.selectable_value(&mut self.settings.cursor, Cursor::Underline, "Underline");
            });
        });
        ui::panel(ui, t, |ui| {
            ui.label(ui::section("Display"));
            ui.horizontal(|ui| {
                ui.label("Text size");
                ui.add(egui::Slider::new(&mut self.settings.font_size, 12..=26).suffix(" pt"));
                ui.checkbox(&mut self.settings.blink, "Blink cursor");
            });
            ui.label(
                RichText::new("Aa Bb 012345   >_")
                    .font(FontId::monospace(self.settings.font_size as f32))
                    .color(t.accent),
            );
        });
        ui.label(ui::small(t, "Only these preferences and the app appearance are saved. Terminal contents and search stay in memory."));
    }

    fn workspace(&mut self, ui: &mut Ui) {
        let t = self.shell.t;
        if self.tabs.is_empty() {
            ui::empty(
                ui,
                t,
                "\u{e756}",
                "No open terminals",
                "Choose a local shell and folder or press Ctrl+Shift+T.",
            );
            ui.vertical_centered(|ui| {
                if ui::primary(ui, t, "New tab").clicked() {
                    self.page = NEW_TAB;
                }
            });
            return;
        }
        if let Some(action) = toolbar(ui, t, &self.tabs, self.active) {
            match action {
                Tool::Activate(index) => self.activate(index),
                Tool::Close(index) => self.request_close(index),
                Tool::Default => self.open(ui.ctx(), self.settings.profile),
                Tool::Choose => self.page = NEW_TAB,
                Tool::Find => self.tabs[self.active].find(),
                Tool::Copy => {
                    self.tabs[self.active].client.send(Command::Copy {
                        interrupt_if_empty: false,
                    });
                    self.tabs[self.active].view.focus = true;
                }
                Tool::Paste => {
                    self.tabs[self.active].view.focus = true;
                    ui.ctx().send_viewport_cmd(ViewportCommand::RequestPaste);
                    ui.ctx().request_repaint();
                }
            }
        }
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let mut restart = false;
        let mut choose = false;
        if let Status::Failed(error) = &tab.status {
            ui::panel(ui, t, |ui| {
                ui.label(RichText::new(error).color(t.danger));
                ui.add(Label::new(ui::small(t, tab.directory.display().to_string())).truncate());
                ui.horizontal(|ui| {
                    restart = ui.button("Retry in a new tab").clicked();
                    choose = ui.button("Choose a different folder or shell").clicked();
                });
            });
        }
        if tab.closing() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Closing this terminal…");
            });
        } else if !matches!(tab.status, Status::Failed(_)) || tab.view.picture.is_some() {
            let blocked = self.dialog.is_some();
            ui.push_id(tab.id, |ui| {
                if tab.find.is_some() {
                    find_bar(ui, t, tab, blocked);
                }
                let height = (ui.available_height() - 36. - ui.spacing().item_spacing.y).max(80.);
                let review = ui
                    .allocate_ui(vec2(ui.available_width(), height), |ui| {
                        tab.view.show(
                            ui,
                            &tab.client,
                            view::Options {
                                t,
                                font: self.settings.font_size as f32,
                                blink: self.settings.blink,
                                live: matches!(tab.status, Status::Running),
                                blocked,
                            },
                        )
                    })
                    .inner;
                if let Some(text) = review {
                    self.dialog = Some(Dialog::Review(tab.id, text));
                }
                restart |= status_line(ui, t, tab);
            });
        }
        if choose {
            self.directory.clone_from(&tab.directory);
            self.page = NEW_TAB;
        } else if restart {
            let program = tab.shell.clone();
            let directory = tab.directory.clone();
            if tab.view.picture.is_none() && matches!(tab.status, Status::Failed(_)) {
                self.remove(self.active);
            }
            self.start(ui.ctx(), program, directory);
        }
    }

    fn confirm(&mut self, ctx: &Context) {
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        let t = self.shell.t;
        let mut cancel = false;
        let mut confirm = false;
        let modal = egui::Modal::new("terminal confirmation".into()).frame(ui::card(t)).show(ctx, |ui| {
            ui.set_width(460.);
            let (label, color) = match &dialog {
                Dialog::Review(_, paste) => {
                    ui.label(ui::section("Review paste"));
                    ui.label("This text contains line breaks or control characters. They have been replaced with spaces. Only the line below will be sent, without Enter.");
                    ScrollArea::vertical().max_height(160.).show(ui, |ui| {
                        ui.add(Label::new(RichText::new(paste.preview()).monospace()).wrap());
                    });
                    ("Paste one line", t.accent)
                }
                Dialog::Close(id) => {
                    if let Some((index, tab)) = self.tabs.iter().enumerate().find(|(_, tab)| tab.id == *id) {
                        ui.label(ui::section(format!("Close tab {} · {}?", index + 1, tab.shell.profile.name())));
                        ui.add(Label::new(ui::small(t, format!("Start: {}", tab.directory.display()))).truncate());
                    }
                    ui.label("The shell and its child processes will stop. Unsaved work and this tab’s scrollback will be lost.");
                    ("Stop and close", t.danger)
                }
                Dialog::CloseAll => {
                    let count = self.tabs.iter().filter(|tab| tab.status.live()).count();
                    ui.label(ui::section("Close Rusty Terminal?"));
                    ui.label(format!("Running shells: {count}. Their child processes will also stop. Unsaved work and all scrollback will be lost."));
                    ("Stop all and quit", t.danger)
                }
            };
            ui.add_space(6.);
            ui.horizontal(|ui| {
                cancel = ui.button("Cancel").clicked();
                confirm = ui.add(Button::new(RichText::new(label).color(t.contrast)).fill(color)).clicked();
            });
        });
        if confirm {
            match dialog {
                Dialog::Close(id) => {
                    if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) {
                        tab.stop();
                    }
                }
                Dialog::CloseAll => {
                    self.quitting = true;
                    for tab in &mut self.tabs {
                        tab.stop();
                    }
                }
                Dialog::Review(id, paste) => {
                    if let Some(tab) = self.tabs.get_mut(self.active)
                        && tab.id == id
                        && matches!(tab.status, Status::Running)
                    {
                        tab.client.send(Command::Paste(paste));
                    } else {
                        self.shell
                            .notice("The original tab is no longer running. Nothing was pasted.");
                    }
                }
            }
        } else if !cancel && !modal.should_close() {
            self.dialog = Some(dialog);
            return;
        }
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.view.focus = true;
        }
        ctx.request_repaint();
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.poll(ctx);
        if self.quitting {
            if self.tabs.is_empty() {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            ui::body(self.shell.t).show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Closing local terminals…");
                });
            });
            return;
        }
        let before = self.settings;
        let old_page = self.page;
        if self.dialog.is_none() && self.picker.is_none() {
            self.shortcuts(ctx);
            let mut dropped = ui::dropped(ctx);
            if dropped.len() == 1 {
                self.folder(dropped.remove(0));
            } else if !dropped.is_empty() {
                self.shell.notice("Drop one local folder at a time.");
            }
        }
        self.shell.nav(
            ctx,
            &mut self.page,
            &[
                ("\u{e756}", "Terminals"),
                ("\u{e710}", "New tab"),
                ("\u{e713}", "Preferences"),
                ("\u{e765}", "Shortcuts"),
            ],
            "Ctrl+Shift+T   Quick tab",
        );
        if old_page != self.page && self.page == TERMINALS {
            self.activate(self.active);
        }
        let t = self.shell.t;
        if self.page == TERMINALS {
            CentralPanel::default()
                .frame(Frame::NONE.fill(t.base).inner_margin(Margin::same(12)))
                .show(ctx, |ui| {
                    ui.spacing_mut().item_spacing.y = 7.;
                    self.workspace(ui);
                });
        } else {
            ui::body(t).show(ctx, |ui| {
                ScrollArea::vertical()
                    .id_salt(self.page)
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.page {
                        NEW_TAB => self.launcher(ui),
                        PREFERENCES => self.preferences(ui),
                        _ => keys(ui, t),
                    });
            });
        }
        if before != self.settings {
            self.settings.save(&mut self.shell);
        }
        self.confirm(ctx);
        self.shell.finish(ctx);
    }
}

enum Tool {
    Activate(usize),
    Close(usize),
    Default,
    Choose,
    Find,
    Copy,
    Paste,
}

fn toolbar(ui: &mut Ui, t: Palette, tabs: &[Tab], active: usize) -> Option<Tool> {
    let mut action = None;
    let strip = (ui.available_width() - 242.).max(180.);
    let count = tabs.len();
    let overflow = count as f32 * 118. > strip;
    let room = if overflow { strip - 92. } else { strip };
    let shown = ((room / 118.) as usize).clamp(1, count);
    let start = active.saturating_sub(shown / 2).min(count - shown);
    let width = (room / shown as f32 - 4.).min(168.);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.;
        ui.allocate_ui_with_layout(
            vec2(strip, 42.),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_width(strip);
                if overflow
                    && ui::glyph_button(ui, "\u{e76b}", "Previous tab  ·  Ctrl+Shift+Tab").clicked()
                {
                    action = Some(Tool::Activate((active + count - 1) % count));
                }
                for (index, tab) in tabs.iter().enumerate().skip(start).take(shown) {
                    let selected = index == active;
                    let (_, rect) = ui.allocate_space(vec2(width, 40.));
                    let id = ui.id().with(("tab", tab.id));
                    let close =
                        Rect::from_center_size(rect.right_center() - vec2(16., 0.), vec2(27., 30.));
                    let mut body = rect;
                    body.max.x = close.left();
                    let pick = ui
                        .interact(body, id, Sense::click())
                        .on_hover_cursor(CursorIcon::PointingHand);
                    let remove = ui
                        .interact(close, id.with("close"), Sense::click())
                        .on_hover_cursor(CursorIcon::PointingHand);
                    let name = format!("{}  {}", index + 1, tab.shell.profile.short());
                    pick.widget_info(|| {
                        egui::WidgetInfo::selected(
                            egui::WidgetType::SelectableLabel,
                            true,
                            selected,
                            &name,
                        )
                    });
                    remove.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Close tab")
                    });
                    let painter = ui.painter();
                    let hot = pick.hovered() || pick.has_focus();
                    painter.rect_filled(
                        rect,
                        8.,
                        if selected {
                            t.hover
                        } else if hot {
                            t.surface
                        } else {
                            t.panel
                        },
                    );
                    if selected || pick.has_focus() {
                        painter.hline(
                            rect.shrink(8.).x_range(),
                            rect.bottom() - 1.,
                            Stroke::new(2_f32, t.accent),
                        );
                    }
                    let dot = match tab.status {
                        Status::Failed(_) => t.danger,
                        Status::Starting | Status::Closing => t.warning,
                        _ if tab.unread => t.series[1],
                        Status::Running => t.accent,
                        Status::Exited(_) => t.sub,
                    };
                    painter.circle_filled(
                        rect.left_center() + vec2(12., 0.),
                        if tab.unread { 4.5 } else { 3. },
                        dot,
                    );
                    body.min.x += 22.;
                    ui::text(
                        ui,
                        body,
                        &name,
                        ui::bold(13.),
                        if selected { t.accent } else { t.ink },
                        Align::Min,
                    );
                    if remove.hovered() || remove.has_focus() {
                        painter.rect_filled(close, 6., t.surface);
                    }
                    painter.text(
                        close.center(),
                        Align2::CENTER_CENTER,
                        "\u{e711}",
                        ui::symbol(12.),
                        if remove.hovered() { t.danger } else { t.sub },
                    );
                    if remove.clicked() || pick.middle_clicked() {
                        action = Some(Tool::Close(index));
                    } else if pick.clicked() {
                        action = Some(Tool::Activate(index));
                    }
                    pick.on_hover_text(format!(
                        "{}\nStart: {}",
                        tab.shell.profile.name(),
                        tab.directory.display()
                    ));
                    remove.on_hover_text("Close tab  ·  Ctrl+Shift+W");
                }
                if overflow && ui::glyph_button(ui, "\u{e76c}", "Next tab  ·  Ctrl+Tab").clicked()
                {
                    action = Some(Tool::Activate((active + 1) % count));
                }
            },
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui::glyph_button(ui, "\u{e70d}", "Choose shell and folder  ·  Ctrl+Shift+N")
                .clicked()
            {
                action = Some(Tool::Choose);
            }
            if ui::glyph_button(ui, "\u{e710}", "New default tab  ·  Ctrl+Shift+T").clicked() {
                action = Some(Tool::Default);
            }
            ui.add_space(6.);
            let tab = &tabs[active];
            if ui
                .add_enabled_ui(matches!(tab.status, Status::Running), |ui| {
                    ui::glyph_button(ui, "\u{e77f}", "Paste  ·  Ctrl+Shift+V").clicked()
                })
                .inner
            {
                action = Some(Tool::Paste);
            }
            if ui::glyph_button(ui, "\u{e8c8}", "Copy selection  ·  Ctrl+Shift+C").clicked() {
                action = Some(Tool::Copy);
            }
            if ui::glyph_button(ui, "\u{e721}", "Find in this tab  ·  Ctrl+Shift+F").clicked() {
                action = Some(Tool::Find);
            }
        });
    });
    action
}

fn find_bar(ui: &mut Ui, t: Palette, tab: &mut Tab, blocked: bool) {
    let Some(find) = &mut tab.find else { return };
    let id = ui.id().with("search");
    let mut close = !blocked && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
    let mut step = None;
    if !blocked && ui.memory(|m| m.has_focus(id)) {
        if ui.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::Enter)) {
            step = Some(Direction::Left);
        } else if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)) {
            step = Some(Direction::Right);
        }
    }
    ui.horizontal(|ui| {
        let edit = ui.add(
            TextEdit::singleline(&mut find.text)
                .id(id)
                .hint_text("Find in this tab  ·  literal text")
                .char_limit(128)
                .desired_width((ui.available_width() - 255.).max(100.))
                .margin(Margin::symmetric(9, 8)),
        );
        if edit.changed() {
            find.pending = Some(Instant::now() + Duration::from_millis(140));
        }
        if !blocked && std::mem::take(&mut find.focus) {
            edit.request_focus();
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            close |= ui::glyph_button(ui, "\u{e711}", "Close search  ·  Escape").clicked();
            if ui::glyph_button(ui, "\u{e70d}", "Next match  ·  Enter").clicked() {
                step = Some(Direction::Right);
            }
            if ui::glyph_button(ui, "\u{e70e}", "Previous match  ·  Shift+Enter").clicked() {
                step = Some(Direction::Left);
            }
            let label = if find.pending.is_some() {
                "Finding…"
            } else {
                match tab.view.picture.as_ref().and_then(|p| p.found) {
                    Some(false) => "No match",
                    Some(true) => "Match",
                    None => "",
                }
            };
            ui.label(ui::small(t, label));
        });
    });
    if blocked {
        return;
    }
    if close {
        tab.client.send(Command::View(Action::ClearSelection));
        tab.view.focus = true;
        tab.find = None;
    } else if step.is_some() || find.pending.is_some_and(|time| time <= Instant::now()) {
        tab.client.send(Command::View(Action::Find {
            text: find.text.clone(),
            direction: step.unwrap_or(Direction::Left),
            restart: find.pending.take().is_some(),
        }));
        find.focus = step.is_some();
    } else if let Some(time) = find.pending {
        ui.ctx()
            .request_repaint_after(time.saturating_duration_since(Instant::now()));
    }
}

fn status_line(ui: &mut Ui, t: Palette, tab: &mut Tab) -> bool {
    let mut restart = false;
    ui.horizontal(|ui| {
        match tab.status {
            Status::Running => ui::badge(ui, t, tab.shell.profile.name()),
            Status::Starting => {
                ui.spinner();
                ui.label("Opening…");
            }
            Status::Exited(code) => {
                let color = if code == 0 { t.sub } else { t.warning };
                ui.label(RichText::new(format!("Exited · code {code}")).color(color));
                restart = ui.button("New like this").clicked();
            }
            _ => {}
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if let Some(frame) = &tab.view.picture {
                ui.label(ui::small(
                    t,
                    format!("{} × {}", frame.size.cols, frame.size.rows),
                ))
                .on_hover_text(format!(
                    "Columns × rows  ·  {} scrollback lines",
                    frame.history
                ));
                if frame.offset > 0
                    && ui
                        .button(format!("↓  {} lines", frame.offset))
                        .on_hover_text("Return to live output  ·  Shift+End")
                        .clicked()
                {
                    tab.client
                        .send(Command::View(Action::Scroll(Scroll::Bottom)));
                    tab.view.focus = true;
                }
            }
            let path = format!("Start: {}", tab.directory.display());
            ui.add(Label::new(ui::small(t, &path)).truncate())
                .on_hover_text(path);
        });
    });
    restart
}

fn keys(ui: &mut Ui, t: Palette) {
    ui.heading("Shortcuts");
    for (title, rows) in [
        (
            "Workspace",
            &[
                ("Ctrl+Shift+T", "Open a tab with the default shell"),
                ("Ctrl+Shift+N", "Choose a shell and starting folder"),
                ("Ctrl+Tab / Ctrl+Shift+Tab", "Next / previous tab"),
                ("Ctrl+Shift+W", "Close tab · confirm for live shells"),
                ("Ctrl+, / Ctrl+B", "Preferences / toggle sidebar"),
                ("Ctrl++ / Ctrl+− / Ctrl+0", "Larger / smaller / reset text"),
            ][..],
        ),
        (
            "Scrollback and selection",
            &[
                (
                    "Ctrl+Shift+F",
                    "Find literal text · capitals make it case-sensitive",
                ),
                (
                    "Enter / Shift+Enter",
                    "Next / previous match · Escape closes search",
                ),
                ("Shift+Page Up / Down", "Scroll a page"),
                ("Shift+Home / End", "Oldest output / back to bottom"),
                ("Drag / Alt+drag", "Select text / rectangular selection"),
                ("Double / triple click", "Select word / logical line"),
                ("Ctrl+Shift+A", "Select all retained text"),
                ("Ctrl+Shift+C", "Copy selection"),
                (
                    "Ctrl+C",
                    "Copy selection or interrupt the foreground command",
                ),
                (
                    "Ctrl+V / Ctrl+Shift+V",
                    "Paste · review controls and line breaks first",
                ),
            ][..],
        ),
    ] {
        ui::panel(ui, t, |ui| {
            ui.label(ui::section(title));
            for &(key, description) in rows {
                ui::property(ui, t, key, description);
            }
        });
    }
    ui.label(ui::small(t, "Click the grid to focus it. Tab, arrows, editing keys and F1–F12 go to the shell. Ctrl+B is reserved for the sidebar."));
}
