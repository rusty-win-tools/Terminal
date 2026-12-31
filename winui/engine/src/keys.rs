use alacritty_terminal::term::TermMode;
use anyhow::{Result, bail, ensure};

const MAX_PASTE: usize = 32 * 1024;

fn unsafe_text(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{ad}' | '\u{61c}' | '\u{200b}' | '\u{200e}' | '\u{200f}' |
            '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{206f}' | '\u{feff}')
}

pub fn typed(text: &str, alt: bool) -> Result<Vec<u8>> {
    ensure!(
        text.chars().count() == 1 && !text.chars().any(unsafe_text),
        "Use Paste to review control characters or multiple characters."
    );
    let mut bytes = Vec::with_capacity(5);
    if alt {
        bytes.push(0x1b);
    }
    bytes.extend_from_slice(text.as_bytes());
    Ok(bytes)
}

pub struct Paste(String);

impl Paste {
    pub fn prepare(text: &str) -> Result<Self> {
        ensure!(
            text.len() <= MAX_PASTE,
            "Choose up to 32 KiB of text to paste."
        );
        ensure!(!text.is_empty(), "The clipboard has no text.");
        let line = text.replace("\r\n", "\n").replace(unsafe_text, " ");
        ensure!(
            line == text || !line.trim().is_empty(),
            "Nothing remains after removing control characters."
        );
        Ok(Self(line))
    }

    pub fn text(&self) -> &str {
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

// Windows virtual keys are used only for nonprintable keys and control chords.
// Normal text comes from CharacterReceived, after Windows applies the keyboard layout.
pub fn key(code: u16, shift: bool, ctrl: bool, alt: bool, mode: TermMode) -> Result<Vec<u8>> {
    ensure!(
        !(ctrl && code == 86 || shift && code == 45),
        "Use the reviewed paste action."
    );
    let modifier = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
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
        37 => csi(1, 'D', app),
        38 => csi(1, 'A', app),
        39 => csi(1, 'C', app),
        40 => csi(1, 'B', app),
        36 => csi(1, 'H', app),
        35 => csi(1, 'F', app),
        45 => csi(2, '~', false),
        46 => csi(3, '~', false),
        33 => csi(5, '~', false),
        34 => csi(6, '~', false),
        112..=115 => csi(1, char::from(b'P' + (code - 112) as u8), true),
        116..=123 => csi(
            [15, 17, 18, 19, 20, 21, 23, 24][usize::from(code - 116)],
            '~',
            false,
        ),
        9 if shift => "\x1b[Z".into(),
        _ => {
            let byte = match code {
                27 => 0x1b,
                13 => b'\r',
                8 if ctrl => 0x08,
                8 => 0x7f,
                9 => b'\t',
                _ if ctrl && !alt => match code {
                    32 | 50 => 0,
                    65..=90 => (code - 64) as u8,
                    219 => 0x1b,
                    220 => 0x1c,
                    221 => 0x1d,
                    54 => 0x1e,
                    189 | 191 => 0x1f,
                    _ => bail!("Unsupported control key."),
                },
                _ => bail!("Unsupported terminal key."),
            };
            return Ok(if alt { vec![0x1b, byte] } else { vec![byte] });
        }
    };
    Ok(sequence.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reviewed_text_can_be_pasted_and_never_submits_a_line() {
        let mode = TermMode::BRACKETED_PASTE;
        assert!(typed("a\nb", false).is_err());
        assert!(typed("\u{202e}", false).is_err());
        assert!(key(86, false, true, false, mode).is_err());
        assert!(key(45, true, false, false, mode).is_err());
        assert!(Paste::prepare(&"x".repeat(MAX_PASTE + 1)).is_err());
        let paste = Paste::prepare("left\r\nright\t\u{202e}\x1b[201~").unwrap();
        assert_eq!(paste.text(), "left right   [201~");
        let bytes = paste.encode(mode);
        assert!(bytes.starts_with(b"\x1b[200~") && bytes.ends_with(b"\x1b[201~"));
        assert_eq!(bytes.iter().filter(|&&b| b == 0x1b).count(), 2);
        assert!(!bytes.contains(&b'\r') && !bytes.contains(&b'\n'));
    }

    #[test]
    fn keyboard_mode_and_modifiers_are_preserved() {
        let plain = TermMode::default();
        assert_eq!(key(38, false, false, false, plain).unwrap(), b"\x1b[A");
        assert_eq!(
            key(38, false, false, false, TermMode::APP_CURSOR).unwrap(),
            b"\x1bOA"
        );
        assert_eq!(key(123, true, false, false, plain).unwrap(), b"\x1b[24;2~");
        assert_eq!(key(67, false, true, false, plain).unwrap(), [3]);
        assert_eq!(typed("é", false).unwrap(), "é".as_bytes());
    }
}
