//! Keys -> bytes sent to the PTY (xterm style), one table for every front end: the App's own terminal and the client's
//! mirror go through [`encode`] (egui keys, `keys` feature), the web page sends DOM key names that [`WebKey`] maps onto
//! the same table. Printable characters arrive as text and aren't handled here.

use serde::Deserialize;

/// A key, independent of the UI toolkit
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermKey {
    Enter,
    Backspace,
    Tab,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Insert,
    Delete,
    PageUp,
    PageDown,
    /// F1..F12
    F(u8),
    /// A character key (letters lowercase); only matters together with Ctrl / Alt
    Char(char),
}

impl TermKey {
    /// DOM `KeyboardEvent.key` name -> key. Single characters map to [`TermKey::Char`] (letters lowercased)
    pub fn from_dom(name: &str) -> Option<TermKey> {
        let k = match name {
            "Enter" => TermKey::Enter,
            "Backspace" => TermKey::Backspace,
            "Tab" => TermKey::Tab,
            "Escape" | "Esc" => TermKey::Escape,
            "ArrowUp" | "Up" => TermKey::Up,
            "ArrowDown" | "Down" => TermKey::Down,
            "ArrowLeft" | "Left" => TermKey::Left,
            "ArrowRight" | "Right" => TermKey::Right,
            "Home" => TermKey::Home,
            "End" => TermKey::End,
            "Insert" => TermKey::Insert,
            "Delete" | "Del" => TermKey::Delete,
            "PageUp" => TermKey::PageUp,
            "PageDown" => TermKey::PageDown,
            " " | "Spacebar" => TermKey::Char(' '),
            _ => {
                if let Some(n) = name.strip_prefix('F').and_then(|n| n.parse::<u8>().ok()).filter(|n| (1..=12).contains(n)) {
                    return Some(TermKey::F(n));
                }
                let mut chars = name.chars();
                let c = chars.next()?;
                if chars.next().is_some() {
                    return None;
                }
                TermKey::Char(c.to_ascii_lowercase())
            }
        };
        Some(k)
    }
}

/// Modifier keys. `cmd`: ⌘ on macOS (app shortcuts, except ⌘← / ⌘→)
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Mods {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
    #[serde(alias = "meta")]
    pub cmd: bool,
}

/// xterm modifier parameter: 1 + shift(1) + alt(2) + ctrl(4)
fn modifier_param(m: Mods) -> u8 {
    1 + m.shift as u8 + (m.alt as u8) * 2 + (m.ctrl as u8) * 4
}

/// Bytes for `key`. `app_cursor`: terminal is in application cursor mode (DECCKM, turned on by vim/less etc.).
/// `alt_is_meta`: Alt+letter sends ESC + letter (off on macOS, where Option combos make characters)
pub fn encode_key(key: TermKey, m: Mods, app_cursor: bool, alt_is_meta: bool) -> Option<Vec<u8>> {
    // ⌘← / ⌘→: jump to start / end of line. Following iTerm2's convention, send Ctrl-A / Ctrl-E,
    // which zsh (Home/End unbound by default), bash, readline, and all kinds of TUIs understand
    if m.cmd && !m.alt && !m.ctrl && !m.shift {
        match key {
            TermKey::Left => return Some(vec![0x01]),
            TermKey::Right => return Some(vec![0x05]),
            _ => {}
        }
    }
    // Other ⌘ combos are app shortcuts and aren't sent to the terminal
    if m.cmd {
        return None;
    }
    let param = modifier_param(m);

    // Arrows / Home / End: without modifiers, depends on application cursor mode; with modifiers, CSI 1;m X
    let cursor = |c: char| -> Vec<u8> {
        if param > 1 {
            format!("\x1b[1;{param}{c}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{c}").into_bytes()
        } else {
            format!("\x1b[{c}").into_bytes()
        }
    };
    // PageUp/Delete etc.: CSI n ~ or CSI n;m ~
    let tilde = |n: u8| -> Vec<u8> {
        if param > 1 {
            format!("\x1b[{n};{param}~").into_bytes()
        } else {
            format!("\x1b[{n}~").into_bytes()
        }
    };
    let ss3 = |c: char| -> Vec<u8> {
        if param > 1 {
            format!("\x1b[1;{param}{c}").into_bytes()
        } else {
            format!("\x1bO{c}").into_bytes()
        }
    };

    let bytes = match key {
        TermKey::Enter => {
            if m.alt { b"\x1b\r".to_vec() } else { b"\r".to_vec() }
        }
        TermKey::Backspace => {
            if m.ctrl { vec![0x08] } else if m.alt { b"\x1b\x7f".to_vec() } else { vec![0x7f] }
        }
        TermKey::Tab => {
            if m.shift { b"\x1b[Z".to_vec() } else { b"\t".to_vec() }
        }
        TermKey::Escape => vec![0x1b],
        TermKey::Up => cursor('A'),
        TermKey::Down => cursor('B'),
        TermKey::Right => cursor('C'),
        TermKey::Left => cursor('D'),
        TermKey::Home => cursor('H'),
        TermKey::End => cursor('F'),
        TermKey::Insert => tilde(2),
        TermKey::Delete => tilde(3),
        TermKey::PageUp => tilde(5),
        TermKey::PageDown => tilde(6),
        TermKey::F(1) => ss3('P'),
        TermKey::F(2) => ss3('Q'),
        TermKey::F(3) => ss3('R'),
        TermKey::F(4) => ss3('S'),
        TermKey::F(n @ 5..=12) => tilde([15, 17, 18, 19, 20, 21, 23, 24][n as usize - 5]),
        TermKey::F(_) => return None,
        TermKey::Char(c) if m.ctrl => vec![ctrl_byte(c)?],
        // Alt+letter acts as Meta (ESC prefix)
        TermKey::Char(c) if m.alt && alt_is_meta && c.is_ascii_alphabetic() => {
            let c = c as u8;
            vec![0x1b, if m.shift { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() }]
        }
        TermKey::Char(_) => return None,
    };
    Some(bytes)
}

/// Ctrl+letter -> 0x01..0x1A; plus a few traditional control characters
fn ctrl_byte(c: char) -> Option<u8> {
    if c.is_ascii_alphabetic() {
        return Some(c.to_ascii_lowercase() as u8 - b'a' + 1);
    }
    let b = match c {
        ' ' | '2' | '@' => 0x00,
        '[' => 0x1b,
        '\\' => 0x1c,
        ']' => 0x1d,
        '^' | '6' => 0x1e,
        '/' | '-' | '_' => 0x1f,
        _ => return None,
    };
    Some(b)
}

/// A key pressed on the web page: DOM `KeyboardEvent.key` plus modifiers, e.g. `{"key":"ArrowUp"}`, `{"key":"c","ctrl":true}`
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct WebKey {
    pub key: String,
    #[serde(flatten)]
    pub mods: Mods,
}

impl WebKey {
    /// The browser already turns macOS Option combos into characters (sent as text), so a letter that still arrives with
    /// Alt is meant as Meta
    pub fn bytes(&self, app_cursor: bool) -> Option<Vec<u8>> {
        encode_key(TermKey::from_dom(&self.key)?, self.mods, app_cursor, true)
    }
}

/// egui key -> bytes (the App's terminal and the client's mirror)
#[cfg(feature = "keys")]
pub fn encode(key: egui::Key, m: egui::Modifiers, app_cursor: bool) -> Option<Vec<u8>> {
    use egui::Key;
    let k = match key {
        Key::Enter => TermKey::Enter,
        Key::Backspace => TermKey::Backspace,
        Key::Tab => TermKey::Tab,
        Key::Escape => TermKey::Escape,
        Key::ArrowUp => TermKey::Up,
        Key::ArrowDown => TermKey::Down,
        Key::ArrowLeft => TermKey::Left,
        Key::ArrowRight => TermKey::Right,
        Key::Home => TermKey::Home,
        Key::End => TermKey::End,
        Key::Insert => TermKey::Insert,
        Key::Delete => TermKey::Delete,
        Key::PageUp => TermKey::PageUp,
        Key::PageDown => TermKey::PageDown,
        Key::F1 => TermKey::F(1),
        Key::F2 => TermKey::F(2),
        Key::F3 => TermKey::F(3),
        Key::F4 => TermKey::F(4),
        Key::F5 => TermKey::F(5),
        Key::F6 => TermKey::F(6),
        Key::F7 => TermKey::F(7),
        Key::F8 => TermKey::F(8),
        Key::F9 => TermKey::F(9),
        Key::F10 => TermKey::F(10),
        Key::F11 => TermKey::F(11),
        Key::F12 => TermKey::F(12),
        Key::Space => TermKey::Char(' '),
        Key::OpenBracket => TermKey::Char('['),
        Key::Backslash => TermKey::Char('\\'),
        Key::CloseBracket => TermKey::Char(']'),
        Key::Slash => TermKey::Char('/'),
        Key::Minus => TermKey::Char('-'),
        Key::Num2 => TermKey::Char('2'),
        _ => {
            let name = key.name();
            let c = name.chars().next().filter(|c| name.len() == 1 && c.is_ascii_alphabetic())?;
            TermKey::Char(c.to_ascii_lowercase())
        }
    };
    let mods = Mods { shift: m.shift, alt: m.alt, ctrl: m.ctrl, cmd: m.mac_cmd };
    encode_key(k, mods, app_cursor, !cfg!(target_os = "macos"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Mods = Mods { shift: false, alt: false, ctrl: false, cmd: false };
    const CTRL: Mods = Mods { shift: false, alt: false, ctrl: true, cmd: false };
    const CMD: Mods = Mods { shift: false, alt: false, ctrl: false, cmd: true };

    #[test]
    fn basic_keys() {
        assert_eq!(encode_key(TermKey::Enter, NONE, false, true).unwrap(), b"\r");
        assert_eq!(encode_key(TermKey::Backspace, NONE, false, true).unwrap(), b"\x7f");
        assert_eq!(encode_key(TermKey::Delete, NONE, false, true).unwrap(), b"\x1b[3~");
        assert_eq!(encode_key(TermKey::F(5), NONE, false, true).unwrap(), b"\x1b[15~");
        assert_eq!(encode_key(TermKey::F(12), NONE, false, true).unwrap(), b"\x1b[24~");
        assert_eq!(encode_key(TermKey::F(13), NONE, false, true), None);
    }

    #[test]
    fn arrows_follow_cursor_mode() {
        assert_eq!(encode_key(TermKey::Up, NONE, false, true).unwrap(), b"\x1b[A");
        assert_eq!(encode_key(TermKey::Up, NONE, true, true).unwrap(), b"\x1bOA");
        let shift = Mods { shift: true, ..NONE };
        assert_eq!(encode_key(TermKey::Left, shift, true, true).unwrap(), b"\x1b[1;2D");
    }

    #[test]
    fn ctrl_letters() {
        assert_eq!(encode_key(TermKey::Char('c'), CTRL, false, true).unwrap(), vec![3]);
        assert_eq!(encode_key(TermKey::Char('a'), CTRL, false, true).unwrap(), vec![1]);
        assert_eq!(encode_key(TermKey::Char(' '), CTRL, false, true).unwrap(), vec![0]);
        assert_eq!(encode_key(TermKey::Char('['), CTRL, false, true).unwrap(), vec![0x1b]);
    }

    #[test]
    fn cmd_arrows_jump_to_line_edges() {
        assert_eq!(encode_key(TermKey::Left, CMD, false, true).unwrap(), vec![0x01]);
        assert_eq!(encode_key(TermKey::Right, CMD, true, true).unwrap(), vec![0x05]);
        // ⌘ combos with other modifiers are still app shortcuts
        assert_eq!(encode_key(TermKey::Left, Mods { alt: true, ..CMD }, false, true), None);
        assert_eq!(encode_key(TermKey::Char('a'), CMD, false, true), None);
    }

    #[test]
    fn plain_characters_go_through_text() {
        assert_eq!(encode_key(TermKey::Char('a'), NONE, false, true), None);
        let alt = Mods { alt: true, ..NONE };
        assert_eq!(encode_key(TermKey::Char('b'), alt, false, true).unwrap(), b"\x1bb");
        assert_eq!(encode_key(TermKey::Char('b'), alt, false, false), None);
    }

    #[test]
    fn web_keys_use_the_same_table() {
        let k = |json: &str| serde_json::from_str::<WebKey>(json).unwrap();
        assert_eq!(k(r#"{"key":"ArrowUp"}"#).bytes(false).unwrap(), b"\x1b[A");
        assert_eq!(k(r#"{"key":"ArrowUp"}"#).bytes(true).unwrap(), b"\x1bOA");
        assert_eq!(k(r#"{"key":"C","ctrl":true,"shift":true}"#).bytes(false).unwrap(), vec![3]);
        assert_eq!(k(r#"{"key":"Tab","shift":true}"#).bytes(false).unwrap(), b"\x1b[Z");
        assert_eq!(k(r#"{"key":"ArrowLeft","meta":true}"#).bytes(false).unwrap(), vec![1]);
        assert_eq!(k(r#"{"key":"PageDown"}"#).bytes(false).unwrap(), b"\x1b[6~");
        assert_eq!(k(r#"{"key":"Home"}"#).bytes(true).unwrap(), b"\x1bOH");
        assert_eq!(k(r#"{"key":"F2"}"#).bytes(false).unwrap(), b"\x1bOQ");
        assert_eq!(k(r#"{"key":"x","alt":true}"#).bytes(false).unwrap(), b"\x1bx");
        // Plain characters and unknown names produce nothing (they come as text)
        assert_eq!(k(r#"{"key":"a"}"#).bytes(false), None);
        assert_eq!(k(r#"{"key":"Dead"}"#).bytes(false), None);
        assert_eq!(k(r#"{"key":"Process"}"#).bytes(false), None);
    }

    #[cfg(feature = "keys")]
    #[test]
    fn egui_keys_match_the_table() {
        use egui::{Key, Modifiers};
        assert_eq!(encode(Key::C, Modifiers::CTRL, false).unwrap(), vec![3]);
        assert_eq!(encode(Key::Space, Modifiers::CTRL, false).unwrap(), vec![0]);
        assert_eq!(encode(Key::ArrowUp, Modifiers::NONE, true).unwrap(), b"\x1bOA");
        assert_eq!(encode(Key::ArrowLeft, Modifiers::MAC_CMD, false).unwrap(), vec![1]);
        assert_eq!(encode(Key::A, Modifiers::MAC_CMD, false), None);
        assert_eq!(encode(Key::A, Modifiers::NONE, false), None);
        assert_eq!(encode(Key::F7, Modifiers::NONE, false).unwrap(), b"\x1b[18~");
    }
}
