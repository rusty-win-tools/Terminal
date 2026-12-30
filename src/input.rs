use alacritty_terminal::{grid::Scroll, term::TermMode};
use pulse_ui::egui::{Event, ImeEvent, Key, Modifiers};

const MAX_PASTE: usize = 32 * 1024;

pub enum Intent {
    Write(Vec<u8>),
    Paste(Paste),
    Review(Paste),
    Copy { interrupt_if_empty: bool },
    Scroll(Scroll),
    Notice(&'static str),
}

pub struct Paste(String);

fn unsafe_in_paste(c: char) -> bool {
    c.is_control()
        || matches!(c,
        '\u{ad}' | '\u{61c}' | '\u{200b}' | '\u{200e}' | '\u{200f}' |
        '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{206f}' | '\u{feff}')
}

impl Paste {
    fn prepare(text: &str) -> Intent {
        if text.len() > MAX_PASTE {
            return Intent::Notice("Paste is limited to 32 KiB. Choose a smaller selection.");
        }
        if text.is_empty() {
            return Intent::Notice("The clipboard has no text.");
        }
        if text.chars().any(unsafe_in_paste) {
            let line = text.replace("\r\n", "\n").replace(unsafe_in_paste, " ");
            if line.trim().is_empty() {
                return Intent::Notice("Nothing to paste after removing control characters.");
            }
            Intent::Review(Self(line))
        } else {
            Intent::Paste(Self(text.to_owned()))
        }
    }

    pub fn preview(&self) -> &str {
        &self.0
    }

    pub fn encode(self, mode: TermMode) -> Vec<u8> {
        if mode.contains(TermMode::BRACKETED_PASTE) {
            format!("\x1b[200~{}\x1b[201~", self.0).into_bytes()
        } else {
            self.0.into_bytes()
        }
    }
}

pub fn translate(event: &Event, modifiers: Modifiers, mode: TermMode) -> Option<Intent> {
    match event {
        Event::Paste(text) => Some(Paste::prepare(text)),
        Event::Copy => Some(Intent::Copy {
            interrupt_if_empty: modifiers.matches_exact(Modifiers::CTRL),
        }),
        Event::Cut if modifiers.shift && !modifiers.ctrl => key(Key::Delete, modifiers, mode),
        Event::Cut => Some(Intent::Write(vec![0x18])),
        Event::Text(text) | Event::Ime(ImeEvent::Commit(text)) => {
            if text.chars().any(unsafe_in_paste) || text.len() > MAX_PASTE {
                return Some(Paste::prepare(text));
            }
            let mut bytes = Vec::new();
            if modifiers.alt && !modifiers.ctrl && matches!(event, Event::Text(_)) {
                bytes.push(0x1b);
            }
            bytes.extend_from_slice(text.as_bytes());
            Some(Intent::Write(bytes))
        }
        Event::Key {
            key: code,
            modifiers,
            pressed: true,
            ..
        } => key(*code, *modifiers, mode),
        _ => None,
    }
}

fn key(code: Key, m: Modifiers, mode: TermMode) -> Option<Intent> {
    use Key::*;
    // Only Event::Paste may transfer clipboard text. Never forward a paste
    // shortcut to a shell line editor that could paste without the review.
    if (code == V && m.ctrl) || (code == Insert && m.shift) {
        return None;
    }
    if m.shift && !m.ctrl && !m.alt {
        let scroll = match code {
            PageUp => Some(Scroll::PageUp),
            PageDown => Some(Scroll::PageDown),
            Home => Some(Scroll::Top),
            End => Some(Scroll::Bottom),
            _ => None,
        };
        if let Some(scroll) = scroll {
            return Some(Intent::Scroll(scroll));
        }
    }
    let modifier = 1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.ctrl);
    let csi = |number: u8, suffix: char, ss3: bool| {
        if modifier != 1 {
            format!("\x1b[{number};{modifier}{suffix}")
        } else if ss3 {
            format!("\x1bO{suffix}")
        } else if number == 1 {
            format!("\x1b[{suffix}")
        } else {
            format!("\x1b[{number}{suffix}")
        }
    };
    let app = mode.contains(TermMode::APP_CURSOR);
    let sequence = match code {
        ArrowUp => csi(1, 'A', app),
        ArrowDown => csi(1, 'B', app),
        ArrowRight => csi(1, 'C', app),
        ArrowLeft => csi(1, 'D', app),
        Home => csi(1, 'H', app),
        End => csi(1, 'F', app),
        Insert => csi(2, '~', false),
        Delete => csi(3, '~', false),
        PageUp => csi(5, '~', false),
        PageDown => csi(6, '~', false),
        F1 => csi(1, 'P', true),
        F2 => csi(1, 'Q', true),
        F3 => csi(1, 'R', true),
        F4 => csi(1, 'S', true),
        F5 => csi(15, '~', false),
        F6 => csi(17, '~', false),
        F7 => csi(18, '~', false),
        F8 => csi(19, '~', false),
        F9 => csi(20, '~', false),
        F10 => csi(21, '~', false),
        F11 => csi(23, '~', false),
        F12 => csi(24, '~', false),
        Tab if m.shift => "\x1b[Z".into(),
        _ => {
            let byte = match code {
                Escape => 0x1b,
                Enter => b'\r',
                Backspace if m.ctrl => 0x08,
                Backspace => 0x7f,
                Tab => b'\t',
                _ if m.ctrl && !m.alt => match code {
                    Space | Num2 => 0,
                    OpenBracket => 0x1b,
                    Backslash => 0x1c,
                    CloseBracket => 0x1d,
                    Num6 => 0x1e,
                    Minus | Slash => 0x1f,
                    _ => match code.name().as_bytes() {
                        [b @ b'A'..=b'Z'] => b - b'A' + 1,
                        _ => return None,
                    },
                },
                _ => return None, // Printable keys arrive as layout-aware Text events.
            };
            return Some(Intent::Write(if m.alt {
                vec![0x1b, byte]
            } else {
                vec![byte]
            }));
        }
    };
    Some(Intent::Write(sequence.into_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_mode_control_keys_and_function_modifiers_use_vt_sequences() {
        let send = |code, mods, mode| {
            let Some(Intent::Write(bytes)) = key(code, mods, mode) else {
                panic!()
            };
            bytes
        };
        let plain = TermMode::default();
        assert_eq!(send(Key::ArrowUp, Modifiers::NONE, plain), b"\x1b[A");
        assert_eq!(
            send(Key::ArrowUp, Modifiers::NONE, TermMode::APP_CURSOR),
            b"\x1bOA"
        );
        assert_eq!(send(Key::ArrowLeft, Modifiers::CTRL, plain), b"\x1b[1;5D");
        assert_eq!(send(Key::F12, Modifiers::SHIFT, plain), b"\x1b[24;2~");
        assert_eq!(send(Key::Z, Modifiers::CTRL, plain), [26]);
        assert_eq!(send(Key::Enter, Modifiers::NONE, plain), b"\r");
        assert!(key(Key::Z, Modifiers::NONE, plain).is_none());
        for (modifiers, should_interrupt) in [
            (Modifiers::CTRL, true),
            (Modifiers::CTRL | Modifiers::SHIFT, false),
            (Modifiers::NONE, false),
        ] {
            let Some(Intent::Copy { interrupt_if_empty }) =
                translate(&Event::Copy, modifiers, plain)
            else {
                panic!()
            };
            assert_eq!(interrupt_if_empty, should_interrupt);
        }
    }

    #[test]
    fn dangerous_paste_requires_review_and_cannot_submit_or_end_a_bracket() {
        assert!(key(Key::V, Modifiers::CTRL, TermMode::default()).is_none());
        assert!(key(Key::Insert, Modifiers::SHIFT, TermMode::default()).is_none());
        for special in [
            "\r",
            "\n",
            "\r\n",
            "\t",
            "\x00",
            "\x03",
            "\x7f",
            "\u{9b}",
            "\u{2028}",
            "\u{202e}",
            "\x1b[201~",
        ] {
            let Intent::Review(text) = Paste::prepare(&format!("left{special}right")) else {
                panic!()
            };
            assert!(!text.preview().chars().any(unsafe_in_paste));
            let bytes = text.encode(TermMode::BRACKETED_PASTE);
            assert!(bytes.starts_with(b"\x1b[200~") && bytes.ends_with(b"\x1b[201~"));
            assert_eq!(bytes.iter().filter(|b| **b == 0x1b).count(), 2);
        }
        let Intent::Paste(text) = Paste::prepare("echo 你好") else {
            panic!()
        };
        assert_eq!(text.encode(TermMode::default()), "echo 你好".as_bytes());
        assert!(matches!(
            Paste::prepare(&"a".repeat(MAX_PASTE + 1)),
            Intent::Notice(_)
        ));
    }
}
