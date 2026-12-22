pub fn strip(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\u{1b}' => skip_escape(&mut chars),
            '\t' => out.push_str("    "),
            '\r' => {}
            ch if ch.is_control() => {}
            ch => out.push(ch),
        }
    }
    out
}

fn skip_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    match chars.next() {
        Some('[') => {
            for ch in chars.by_ref() {
                if ('@'..='~').contains(&ch) {
                    break;
                }
            }
        }
        Some(']') => {
            while let Some(ch) = chars.next() {
                if ch == '\u{7}' {
                    break;
                }
                if ch == '\u{1b}' && chars.peek() == Some(&'\\') {
                    chars.next();
                    break;
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::strip;

    #[test]
    fn removes_colour_codes() {
        assert_eq!(strip("\u{1b}[32mready\u{1b}[0m on :3000"), "ready on :3000");
    }

    #[test]
    fn removes_osc_hyperlinks() {
        assert_eq!(strip("\u{1b}]8;;http://x\u{7}link\u{1b}]8;;\u{1b}\\ end"), "link end");
    }

    #[test]
    fn expands_tabs_and_drops_controls() {
        assert_eq!(strip("a\tb\r\u{8}"), "a    b");
    }

    #[test]
    fn keeps_unicode() {
        assert_eq!(strip("✓ done — ok"), "✓ done — ok");
    }
}
