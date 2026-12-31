use alacritty_terminal::{
    grid::Scroll,
    index::{Direction, Side},
    selection::SelectionType,
    vte::ansi::CursorShape,
};
use anyhow::{Context, Result, bail, ensure};
use rusty_terminal_engine::{
    console::Console,
    frame,
    grid::{Action, Hit, Size},
    keys::Paste,
    pty::{self, Installed, Profile},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::Read,
    os::windows::fs::MetadataExt,
    path::{Component, Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_REPARSE_POINT,
};

const MAX_TABS: usize = 8;
const PREFERENCES: &str = "preferences.json";

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
enum Cursor {
    Bar,
    Underline,
    Block,
}

impl Cursor {
    fn shape(self) -> CursorShape {
        match self {
            Self::Bar => CursorShape::Beam,
            Self::Underline => CursorShape::Underline,
            Self::Block => CursorShape::Block,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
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
    fn validate(self) -> Result<Self> {
        ensure!(
            (12..=26).contains(&self.font_size),
            "Choose a font size from 12 to 26."
        );
        ensure!(
            (500..=5000).contains(&self.scrollback),
            "Choose 500 to 5,000 scrollback lines."
        );
        Ok(self)
    }

    fn load(path: &Path) -> Result<Self> {
        let file = match File::open(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            other => other?,
        };
        let mut bytes = Vec::new();
        file.take(16_385).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 16_384, "Preferences exceed 16 KiB.");
        serde_json::from_slice::<Self>(&bytes)?.validate()
    }
}

struct Tab {
    id: u64,
    program: Installed,
    directory: PathBuf,
    console: Console,
}

struct Review {
    tab: u64,
    serial: u64,
    paste: Paste,
}

fn starting_folder(path: &Path) -> Result<()> {
    ensure!(
        crate::store::local(path) && pty::local_drive(path),
        "Choose an existing folder on a fixed or removable local drive."
    );
    let mut current = PathBuf::new();
    for component in path.components() {
        ensure!(
            !matches!(component, Component::ParentDir),
            "Choose a full starting folder path without parent segments."
        );
        current.push(component);
        if matches!(component, Component::Normal(_)) {
            let info = fs::symlink_metadata(&current).context("Starting folder unavailable.")?;
            ensure!(
                info.is_dir()
                    && info.file_attributes()
                        & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_REPARSE_POINT)
                        == 0,
                "Choose a local folder, not a file, link or online-only location."
            );
        }
    }
    ensure!(path.is_dir(), "Choose an existing folder.");
    Ok(())
}

#[derive(Default)]
pub struct Engine {
    settings: Settings,
    protected: bool,
    programs: Vec<Installed>,
    tabs: Vec<Tab>,
    serial: u64,
    review: Option<Review>,
}

impl Drop for Engine {
    fn drop(&mut self) {
        for tab in &self.tabs {
            tab.console.stop();
        }
    }
}

fn size(request: &Value) -> Result<Size> {
    let number = |field: &str| -> Result<u16> {
        Ok(serde_json::from_value::<u16>(request[field].clone())?.max(1))
    };
    Ok(Size::new(
        number("cols")?,
        number("rows")?,
        number("cellWidth")?,
        number("cellHeight")?,
    ))
}

fn action(request: &Value) -> Result<Action> {
    let hit = || -> Result<Hit> {
        Ok(Hit {
            col: serde_json::from_value(request["col"].clone())?,
            row: serde_json::from_value(request["row"].clone())?,
            side: if request["right"] == true {
                Side::Right
            } else {
                Side::Left
            },
        })
    };
    Ok(match request["action"].as_str().unwrap_or_default() {
        "wheel" => Action::Scroll(Scroll::Delta(
            serde_json::from_value::<i32>(request["lines"].clone())?.clamp(-5000, 5000),
        )),
        "top" => Action::Scroll(Scroll::Top),
        "bottom" => Action::Scroll(Scroll::Bottom),
        "pageUp" => Action::Scroll(Scroll::PageUp),
        "pageDown" => Action::Scroll(Scroll::PageDown),
        "offset" => Action::Offset(serde_json::from_value(request["offset"].clone())?),
        "start" => Action::Start(
            match request["kind"].as_str() {
                Some("word") => SelectionType::Semantic,
                Some("line") => SelectionType::Lines,
                Some("block") => SelectionType::Block,
                _ => SelectionType::Simple,
            },
            hit()?,
        ),
        "extend" => Action::Extend(hit()?),
        "all" => Action::SelectAll,
        "clear" => Action::ClearSelection,
        "find" => {
            let text = request["query"].as_str().context("Enter search text.")?;
            ensure!(text.chars().count() <= 512, "Search up to 512 characters.");
            Action::Find {
                text: text.to_owned(),
                direction: if request["previous"] == true {
                    Direction::Left
                } else {
                    Direction::Right
                },
                restart: request["restart"] == true,
            }
        }
        _ => bail!("Unknown terminal view command."),
    })
}

impl Engine {
    pub fn handle(&mut self, request: &Value) -> Result<Value> {
        let op = request["op"].as_str().unwrap_or_default();
        match op {
            "reviewFolder" => {
                let paths: Vec<PathBuf> = serde_json::from_value(request["paths"].clone())?;
                let [path] = paths.as_slice() else {
                    bail!("Choose one local starting folder.");
                };
                starting_folder(path)?;
                return Ok(json!(path));
            }
            "init" => {
                let path = crate::data_dir()?.join(PREFERENCES);
                let loaded = Settings::load(&path);
                self.protected = loaded.is_err();
                self.settings = loaded.unwrap_or_default();
                let home = std::env::var_os("USERPROFILE")
                    .map(PathBuf::from)
                    .filter(|p| pty::local_drive(p))
                    .unwrap_or_else(|| PathBuf::from(r"C:\"));
                return Ok(json!({
                    "settings":self.settings, "home":home, "protected":self.protected,
                    "shells":self.discover()
                }));
            }
            "profiles" => return Ok(self.discover()),
            "preferences" => {
                let next = Settings::deserialize(&request["settings"])?.validate()?;
                let path = crate::data_dir()?.join(PREFERENCES);
                ensure!(
                    !self.protected || !path.try_exists()?,
                    "Preferences are unreadable. Back up the file and move it aside before saving."
                );
                ensure!(
                    Settings::load(&path)? == self.settings,
                    "Preferences changed in another window. Reopen to reload."
                );
                crate::store::save(&path, serde_json::to_vec(&next)?)?;
                self.settings = next;
                self.protected = false;
                return Ok(json!(next));
            }
            "launch" => return self.launch(request),
            "poll" => return self.poll(request),
            "cancelPaste" => {
                self.review = None;
                return Ok(Value::Null);
            }
            _ => {}
        }
        let id = request["id"].as_u64().context("Choose a terminal tab.")?;
        let index = self
            .tabs
            .iter()
            .position(|t| t.id == id)
            .context("This tab has closed.")?;
        let console = &self.tabs[index].console;
        match op {
            "close" => {
                ensure!(
                    !console.live() || request["confirmed"] == true,
                    "Confirm before stopping a running shell."
                );
                if self.review.as_ref().is_some_and(|p| p.tab == id) {
                    self.review = None;
                }
                self.tabs.remove(index);
            }
            "resize" => console.resize(size(request)?)?,
            "view" => {
                let action = action(request)?;
                let scroll = if matches!(action, Action::Extend(_)) {
                    request["scroll"].as_i64().unwrap_or_default().clamp(-4, 4) as i32
                } else {
                    0
                };
                console.view(action, scroll);
            }
            "char" => console.character(
                request["text"].as_str().context("Type a character.")?,
                request["alt"] == true,
            )?,
            "key" => console.key(
                serde_json::from_value(request["code"].clone())?,
                request["shift"] == true,
                request["ctrl"] == true,
                request["alt"] == true,
            )?,
            "copy" => return Ok(json!(console.copy(request["interrupt"] == true)?)),
            "preparePaste" => {
                ensure!(console.live(), "This shell has exited.");
                return self.prepare_paste(id, &request["text"]);
            }
            "approvePaste" => {
                let paste = self.take_paste(id, &request["review"])?;
                self.tabs[index].console.paste(paste)?;
            }
            _ => bail!("Unknown terminal command."),
        }
        Ok(Value::Null)
    }

    fn prepare_paste(&mut self, tab: u64, input: &Value) -> Result<Value> {
        self.review = None;
        let text = input.as_str().context("Choose clipboard text.")?;
        let paste = Paste::prepare(text)?;
        self.serial += 1;
        let result = json!({"review":self.serial,"text":paste.text(),"cleaned":paste.text()!=text});
        self.review = Some(Review {
            tab,
            serial: self.serial,
            paste,
        });
        Ok(result)
    }

    fn take_paste(&mut self, tab: u64, serial: &Value) -> Result<Paste> {
        let reviewed = self.review.take().context("Review the paste first.")?;
        ensure!(
            reviewed.tab == tab && *serial == reviewed.serial,
            "Review this paste again."
        );
        Ok(reviewed.paste)
    }

    fn discover(&mut self) -> Value {
        self.programs = Profile::ALL
            .into_iter()
            .filter_map(Profile::installed)
            .collect();
        let entries = Profile::ALL.map(|profile| {
            let path = self
                .programs
                .iter()
                .find(|p| p.profile == profile)
                .map(|p| &p.path);
            json!({"profile":profile,"name":profile.name(),"path":path})
        });
        json!(entries)
    }

    fn launch(&mut self, request: &Value) -> Result<Value> {
        ensure!(
            self.tabs.len() < MAX_TABS,
            "Close a tab first. Up to eight terminals can be open."
        );
        let profile = Profile::deserialize(&request["profile"])?;
        let program = self
            .programs
            .iter()
            .find(|p| p.profile == profile)
            .context("Refresh installed shells and choose an available profile.")?
            .clone();
        let directory = PathBuf::from(
            request["directory"]
                .as_str()
                .context("Choose a local folder.")?,
        );
        starting_folder(&directory)?;
        ensure!(
            profile.installed().is_some_and(|p| p.path == program.path),
            "The shell location changed. Refresh and check its path before launching."
        );
        let console = Console::open(
            program.launch(directory.clone()),
            size(request)?,
            self.settings.scrollback,
            self.settings.cursor.shape(),
        )?;
        self.serial += 1;
        self.tabs.push(Tab {
            id: self.serial,
            program,
            directory,
            console,
        });
        Ok(json!(self.serial))
    }

    fn poll(&mut self, request: &Value) -> Result<Value> {
        let active = request["id"].as_u64();
        let mut tabs = Vec::new();
        let mut picture = None;
        let mut notice = None;
        for tab in &mut self.tabs {
            let selected = Some(tab.id) == active;
            let status = tab.console.status().to_owned();
            tabs.push(json!({
                "id":tab.id, "profile":tab.program.profile, "name":tab.program.profile.short(),
                "directory":tab.directory, "live":tab.console.live(), "status":status,
                "activity":tab.console.activity(selected)
            }));
            if selected {
                notice = tab.console.notice();
                picture = tab
                    .console
                    .picture(request["force"] == true)
                    .map(|picture| frame::render(picture, request["light"] == true));
            }
        }
        Ok(json!({"tabs":tabs, "frame":picture, "notice":notice}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusty_terminal_engine::grid::Screen;

    #[test]
    fn folder_review_accepts_only_one_local_directory_and_never_starts_a_tab() {
        let mut app = Engine::default();
        let root = std::path::absolute("src").unwrap();
        let file = root.join("app.rs");
        for paths in [
            json!([]),
            json!([file]),
            json!([root, root]),
            json!([r"\\server\folder"]),
            json!(["src"]),
        ] {
            assert!(
                app.handle(&json!({"op":"reviewFolder","paths":paths}))
                    .is_err()
            );
        }
        assert_eq!(
            app.handle(&json!({"op":"reviewFolder","paths":[root]}))
                .unwrap(),
            json!(root)
        );
        assert!(app.programs.is_empty() && app.tabs.is_empty());
    }

    #[test]
    fn search_respects_uppercase_and_rectangle_selection_keeps_its_columns() {
        let mut screen = Screen::new(Size::new(16, 3, 8, 16), 500, CursorShape::Beam);
        screen.feed(b"one TWO\r\ntwo end");
        for (query, hit) in [("two", "TWO"), ("TWO", "TWO")] {
            screen.apply(action(&json!({"action":"find","query":query,"restart":true})).unwrap());
            assert_eq!(screen.selected_text().as_deref(), Some(hit));
        }
        screen.apply(action(&json!({"action":"find","query":"Two","restart":true})).unwrap());
        assert_eq!(screen.picture().unwrap().found, Some(false));
        screen.apply(action(&json!({"action":"start","kind":"block","col":0,"row":0})).unwrap());
        screen.apply(action(&json!({"action":"extend","col":2,"row":1,"right":true})).unwrap());
        assert_eq!(screen.selected_text().unwrap().trim_end(), "one\ntwo");
        screen.apply(action(&json!({"action":"clear"})).unwrap());
        assert_eq!(screen.selected_text(), None);
    }

    #[test]
    fn word_and_line_gestures_select_text_across_soft_wraps() {
        let mut screen = Screen::new(Size::new(12, 4, 8, 16), 500, CursorShape::Beam);
        screen.feed(b"one two\r\nlogical line wraps");
        screen.apply(action(&json!({"action":"start","kind":"word","col":4,"row":0})).unwrap());
        assert_eq!(screen.selected_text().as_deref(), Some("two"));
        screen.apply(action(&json!({"action":"start","kind":"line","col":3,"row":2})).unwrap());
        assert_eq!(
            screen.selected_text().unwrap().trim_end(),
            "logical line wraps"
        );
    }

    #[test]
    fn approval_is_one_use_and_only_for_the_reviewed_text_and_tab() {
        let mut app = Engine::default();
        let first = app.prepare_paste(1, &json!("first")).unwrap();
        let second = app.prepare_paste(1, &json!("second")).unwrap();
        assert!(app.take_paste(1, &first["review"]).is_err());
        assert!(app.take_paste(1, &second["review"]).is_err());
        let other = app.prepare_paste(1, &json!("other")).unwrap();
        assert!(app.take_paste(2, &other["review"]).is_err());
        let cancelled = app.prepare_paste(1, &json!("cancel")).unwrap();
        app.handle(&json!({"op":"cancelPaste"})).unwrap();
        assert!(app.take_paste(1, &cancelled["review"]).is_err());
        let preview = app.prepare_paste(1, &json!("one\r\ntwo")).unwrap();
        let approved = app.take_paste(1, &preview["review"]).unwrap();
        assert_eq!(approved.text(), "one two");
        assert_eq!(preview["text"], approved.text());
        assert!(app.take_paste(1, &preview["review"]).is_err());
    }

    #[test]
    fn pointer_selection_and_search_use_the_same_scrollback_grid() {
        let mut screen = Screen::new(Size::new(20, 2, 8, 16), 500, CursorShape::Beam);
        screen.feed(b"one two\r\nthree\r\nfour");
        for request in [
            json!({"action":"top"}),
            json!({"action":"start","col":0,"row":0}),
            json!({"action":"extend","col":2,"row":0,"right":true}),
        ] {
            screen.apply(action(&request).unwrap());
        }
        assert_eq!(screen.selected_text().as_deref(), Some("one"));
        screen.apply(action(&json!({"action":"find","query":"four","restart":true})).unwrap());
        assert_eq!(screen.selected_text().as_deref(), Some("four"));
    }

    #[test]
    fn settings_cannot_persist_shell_commands_history_or_unbounded_scrollback() {
        let mut prefs = json!(Settings::default());
        prefs["scrollback"] = json!(5001);
        assert!(Settings::deserialize(&prefs).unwrap().validate().is_err());
        prefs["scrollback"] = json!(500);
        prefs["command"] = json!("untrusted");
        assert!(Settings::deserialize(&prefs).is_err());
        assert!(Profile::deserialize(json!("custom")).is_err());
    }
}
