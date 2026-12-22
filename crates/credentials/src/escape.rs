fn escape(text: &str, keep: impl Fn(u8) -> bool, space_plus: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') || keep(byte) {
            out.push(char::from(byte));
        } else if byte == b' ' && space_plus {
            out.push('+');
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub fn query_escape(text: &str) -> String {
    escape(text, |_| false, true)
}

pub fn path_escape(text: &str) -> String {
    escape(text, |b| matches!(b, b'$' | b'&' | b'+' | b':' | b'=' | b'@'), false)
}

pub fn json_escape(text: &str) -> String {
    let quoted = serde_json::Value::String(text.to_owned()).to_string();
    quoted[1..quoted.len() - 1].to_owned()
}

pub fn html_safe_json_escape(text: &str) -> String {
    json_escape(text).replace('<', "\\u003c").replace('>', "\\u003e").replace('&', "\\u0026")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_match_go() {
        assert_eq!(query_escape("a b/c?d=e&f"), "a+b%2Fc%3Fd%3De%26f");
        assert_eq!(path_escape("a b/c:d@e"), "a%20b%2Fc:d@e");
        assert_eq!(json_escape("a\"b\\c\n"), "a\\\"b\\\\c\\n");
        assert_eq!(html_safe_json_escape("<&>"), "\\u003c\\u0026\\u003e");
    }
}
