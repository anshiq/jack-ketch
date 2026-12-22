#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputMode {
    pub app_cursor: bool,
    pub bracketed_paste: bool,
}

pub fn encode(key: &str, typed: Option<&str>, mods: Mods, mode: InputMode) -> Option<Vec<u8>> {
    let sequence = named(key, mods, mode).or_else(|| control(key, mods)).or_else(|| text(key, typed, mods))?;
    if mods.alt && !sequence.starts_with(b"\x1b") {
        let mut prefixed = Vec::with_capacity(sequence.len() + 1);
        prefixed.push(0x1b);
        prefixed.extend(sequence);
        return Some(prefixed);
    }
    Some(sequence)
}

pub fn paste(text: &str, mode: InputMode) -> Vec<u8> {
    let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
    if !mode.bracketed_paste {
        return normalized.into_bytes();
    }
    let mut out = Vec::with_capacity(normalized.len() + 12);
    out.extend_from_slice(b"\x1b[200~");
    out.extend_from_slice(normalized.replace("\x1b[201~", "").as_bytes());
    out.extend_from_slice(b"\x1b[201~");
    out
}

fn modifier_param(mods: Mods) -> Option<u8> {
    let value = 1 + u8::from(mods.shift) + 2 * u8::from(mods.alt) + 4 * u8::from(mods.ctrl);
    (value > 1).then_some(value)
}

fn cursor(final_byte: char, mods: Mods, mode: InputMode) -> Vec<u8> {
    match modifier_param(mods) {
        Some(param) => format!("\x1b[1;{param}{final_byte}").into_bytes(),
        None if mode.app_cursor => format!("\x1bO{final_byte}").into_bytes(),
        None => format!("\x1b[{final_byte}").into_bytes(),
    }
}

fn tilde(code: u8, mods: Mods) -> Vec<u8> {
    match modifier_param(mods) {
        Some(param) => format!("\x1b[{code};{param}~").into_bytes(),
        None => format!("\x1b[{code}~").into_bytes(),
    }
}

fn named(key: &str, mods: Mods, mode: InputMode) -> Option<Vec<u8>> {
    let bytes = match key {
        "enter" => b"\r".to_vec(),
        "backspace" if mods.ctrl => vec![0x08],
        "backspace" => vec![0x7f],
        "tab" if mods.shift => b"\x1b[Z".to_vec(),
        "tab" => b"\t".to_vec(),
        "escape" => vec![0x1b],
        "space" if mods.ctrl => vec![0x00],
        "space" => b" ".to_vec(),
        "up" => cursor('A', mods, mode),
        "down" => cursor('B', mods, mode),
        "right" => cursor('C', mods, mode),
        "left" => cursor('D', mods, mode),
        "home" => cursor('H', mods, mode),
        "end" => cursor('F', mods, mode),
        "insert" => tilde(2, mods),
        "delete" => tilde(3, mods),
        "pageup" => tilde(5, mods),
        "pagedown" => tilde(6, mods),
        "f1" => b"\x1bOP".to_vec(),
        "f2" => b"\x1bOQ".to_vec(),
        "f3" => b"\x1bOR".to_vec(),
        "f4" => b"\x1bOS".to_vec(),
        "f5" => tilde(15, mods),
        "f6" => tilde(17, mods),
        "f7" => tilde(18, mods),
        "f8" => tilde(19, mods),
        "f9" => tilde(20, mods),
        "f10" => tilde(21, mods),
        "f11" => tilde(23, mods),
        "f12" => tilde(24, mods),
        _ => return None,
    };
    Some(bytes)
}

fn control(key: &str, mods: Mods) -> Option<Vec<u8>> {
    if !mods.ctrl {
        return None;
    }
    let mut chars = key.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let byte = match ch.to_ascii_lowercase() {
        letter @ 'a'..='z' => letter as u8 & 0x1f,
        '@' | '2' => 0x00,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '-' | '7' => 0x1f,
        '8' | '?' => 0x7f,
        _ => return None,
    };
    Some(vec![byte])
}

fn text(key: &str, typed: Option<&str>, mods: Mods) -> Option<Vec<u8>> {
    if mods.ctrl {
        return None;
    }
    if let Some(typed) = typed.filter(|typed| !typed.is_empty()) {
        return Some(typed.as_bytes().to_vec());
    }
    let mut chars = key.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let ch = if mods.shift { ch.to_uppercase().next().unwrap_or(ch) } else { ch };
    Some(ch.to_string().into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Mods = Mods { ctrl: false, alt: false, shift: false };
    const CTRL: Mods = Mods { ctrl: true, alt: false, shift: false };
    const ALT: Mods = Mods { ctrl: false, alt: true, shift: false };
    const SHIFT: Mods = Mods { ctrl: false, alt: false, shift: true };
    const NORMAL: InputMode = InputMode { app_cursor: false, bracketed_paste: false };
    const APP: InputMode = InputMode { app_cursor: true, bracketed_paste: true };

    fn enc(key: &str, typed: Option<&str>, mods: Mods, mode: InputMode) -> Vec<u8> {
        encode(key, typed, mods, mode).expect("key encodes")
    }

    #[test]
    fn printable_uses_typed_text() {
        assert_eq!(enc("a", Some("a"), NONE, NORMAL), b"a");
        assert_eq!(enc("a", Some("A"), SHIFT, NORMAL), b"A");
        assert_eq!(enc("2", Some("@"), SHIFT, NORMAL), b"@");
        assert_eq!(enc("e", Some("é"), NONE, NORMAL), "é".as_bytes());
    }

    #[test]
    fn printable_without_typed_text_falls_back_to_key() {
        assert_eq!(enc("x", None, SHIFT, NORMAL), b"X");
    }

    #[test]
    fn control_letters() {
        assert_eq!(enc("c", None, CTRL, NORMAL), [0x03]);
        assert_eq!(enc("d", None, CTRL, NORMAL), [0x04]);
        assert_eq!(enc("[", None, CTRL, NORMAL), [0x1b]);
        assert_eq!(enc("space", None, CTRL, NORMAL), [0x00]);
    }

    #[test]
    fn alt_prefixes_escape() {
        assert_eq!(enc("b", Some("b"), ALT, NORMAL), b"\x1bb");
    }

    #[test]
    fn editing_keys() {
        assert_eq!(enc("enter", None, NONE, NORMAL), b"\r");
        assert_eq!(enc("backspace", None, NONE, NORMAL), [0x7f]);
        assert_eq!(enc("tab", None, SHIFT, NORMAL), b"\x1b[Z");
        assert_eq!(enc("delete", None, NONE, NORMAL), b"\x1b[3~");
        assert_eq!(enc("pageup", None, NONE, NORMAL), b"\x1b[5~");
    }

    #[test]
    fn arrows_follow_cursor_mode() {
        assert_eq!(enc("up", None, NONE, NORMAL), b"\x1b[A");
        assert_eq!(enc("up", None, NONE, APP), b"\x1bOA");
        assert_eq!(enc("left", None, CTRL, APP), b"\x1b[1;5D");
        assert_eq!(enc("right", None, SHIFT, NORMAL), b"\x1b[1;2C");
    }

    #[test]
    fn function_keys() {
        assert_eq!(enc("f1", None, NONE, NORMAL), b"\x1bOP");
        assert_eq!(enc("f12", None, NONE, NORMAL), b"\x1b[24~");
    }

    #[test]
    fn modifier_only_keys_produce_nothing() {
        assert_eq!(encode("shift", None, SHIFT, NORMAL), None);
        assert_eq!(encode("control", None, CTRL, NORMAL), None);
    }

    #[test]
    fn paste_brackets_and_normalises_newlines() {
        assert_eq!(paste("a\nb", NORMAL), b"a\rb");
        assert_eq!(paste("x\r\ny", APP), b"\x1b[200~x\ry\x1b[201~");
        assert_eq!(paste("evil\x1b[201~tail", APP), b"\x1b[200~eviltail\x1b[201~");
    }
}
