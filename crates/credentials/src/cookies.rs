use jiff::Timestamp;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SetCookie {
    pub name: String,
    pub value: String,
    pub path: String,
    pub max_age: i64,
    pub expires: Option<i64>,
    pub secure: bool,
}

fn http_date(text: &str) -> Option<i64> {
    let parse = |value: &str| jiff::fmt::rfc2822::parse(value).ok().map(|zoned| zoned.timestamp().as_second());
    parse(text).or_else(|| {
        let (day, rest) = text.split_once(", ")?;
        parse(&format!("{day}, {}", rest.replacen('-', " ", 2)))
    })
}

pub fn parse_set_cookie(header: &str) -> Option<SetCookie> {
    let mut parts = header.split(';');
    let (name, value) = parts.next()?.trim().split_once('=')?;
    let name = name.trim();
    if name.is_empty() || name.contains(|c: char| c.is_whitespace() || "()<>@,;:\\\"/[]?={}".contains(c)) {
        return None;
    }
    let value = value.trim();
    let value = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(value);
    let mut cookie = SetCookie { name: name.to_owned(), value: value.to_owned(), ..SetCookie::default() };
    for attribute in parts {
        let attribute = attribute.trim();
        let (key, val) = attribute.split_once('=').map_or((attribute, ""), |(k, v)| (k.trim(), v.trim()));
        match key.to_ascii_lowercase().as_str() {
            "secure" => cookie.secure = true,
            "path" => cookie.path = val.to_owned(),
            "max-age" => {
                if let Ok(seconds) = val.parse::<i64>() {
                    cookie.max_age = if seconds <= 0 { -1 } else { seconds };
                }
            }
            "expires" => cookie.expires = http_date(val),
            _ => {}
        }
    }
    Some(cookie)
}

pub fn parse_cookie_header(header: &str) -> Vec<(String, String)> {
    header
        .split(';')
        .filter_map(|pair| pair.trim().split_once('='))
        .filter(|(name, _)| !name.trim().is_empty())
        .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
        .collect()
}

pub fn expired(cookie: &SetCookie, now: Timestamp) -> bool {
    cookie.max_age < 0 || cookie.value.is_empty() || cookie.expires.is_some_and(|at| at <= now.as_second())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_set_cookie_attributes() {
        let cookie = parse_set_cookie("sid=\"abc\"; Path=/api; Max-Age=60; Secure; HttpOnly").expect("cookie");
        assert_eq!(
            (cookie.name.as_str(), cookie.value.as_str(), cookie.path.as_str(), cookie.max_age, cookie.secure),
            ("sid", "abc", "/api", 60, true)
        );
        let gone = parse_set_cookie("sid=; Max-Age=0").expect("cookie");
        assert_eq!(gone.max_age, -1);
        let dated = parse_set_cookie("a=b; Expires=Wed, 21 Oct 2015 07:28:00 GMT").expect("cookie");
        assert_eq!(dated.expires, Some(1_445_412_480));
        let dashed = parse_set_cookie("a=b; expires=Wed, 21-Oct-2015 07:28:00 GMT").expect("cookie");
        assert_eq!(dashed.expires, Some(1_445_412_480));
        assert!(parse_set_cookie("novalue").is_none());
        assert_eq!(parse_cookie_header("a=1; b=2"), [("a".to_owned(), "1".to_owned()), ("b".to_owned(), "2".to_owned())]);
    }
}
