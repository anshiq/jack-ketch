use std::fmt;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Duration(pub std::time::Duration);

impl Duration {
    pub fn from_secs(seconds: u64) -> Self {
        Self(std::time::Duration::from_secs(seconds))
    }

    pub fn from_millis(millis: u64) -> Self {
        Self(std::time::Duration::from_millis(millis))
    }

    pub fn get(self) -> std::time::Duration {
        self.0
    }

    pub fn is_zero(self) -> bool {
        self.0.is_zero()
    }
}

impl fmt::Display for Duration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&format_duration(self.0))
    }
}

pub fn parse_duration(text: &str) -> Result<std::time::Duration, String> {
    let original = text;
    let text = text.trim();
    if text == "0" {
        return Ok(std::time::Duration::ZERO);
    }
    if text.is_empty() || text.starts_with('-') {
        return Err(format!("invalid duration {original:?}"));
    }
    let text = text.strip_prefix('+').unwrap_or(text);
    let mut rest = text;
    let mut total_nanos: f64 = 0.0;
    while !rest.is_empty() {
        let number_end = rest.find(|ch: char| !ch.is_ascii_digit() && ch != '.').unwrap_or(rest.len());
        let (number, after) = rest.split_at(number_end);
        if number.is_empty() || number == "." {
            return Err(format!("invalid duration {original:?}"));
        }
        let value: f64 = number.parse().map_err(|_| format!("invalid duration {original:?}"))?;
        let unit_end = after.find(|ch: char| ch.is_ascii_digit() || ch == '.').unwrap_or(after.len());
        let (unit, next) = after.split_at(unit_end);
        let scale = match unit {
            "ns" => 1.0,
            "us" | "µs" | "μs" => 1e3,
            "ms" => 1e6,
            "s" => 1e9,
            "m" => 60e9,
            "h" => 3600e9,
            "" => return Err(format!("missing unit in duration {original:?}")),
            other => return Err(format!("unknown unit {other:?} in duration {original:?}")),
        };
        total_nanos += value * scale;
        rest = next;
    }
    if !total_nanos.is_finite() || total_nanos > u64::MAX as f64 {
        return Err(format!("invalid duration {original:?}"));
    }
    Ok(std::time::Duration::from_nanos(total_nanos.round() as u64))
}

pub fn format_duration(duration: std::time::Duration) -> String {
    if duration.is_zero() {
        return "0s".to_owned();
    }
    let nanos = duration.as_nanos();
    if nanos < 1_000 {
        return format!("{nanos}ns");
    }
    if nanos < 1_000_000 {
        return trim_fraction(nanos as f64 / 1e3, "µs");
    }
    if nanos < 1_000_000_000 {
        return trim_fraction(nanos as f64 / 1e6, "ms");
    }
    let whole = duration.as_secs();
    let fraction = duration.subsec_nanos();
    let (hours, minutes, seconds) = (whole / 3600, (whole % 3600) / 60, whole % 60);
    let mut out = String::new();
    if hours > 0 {
        out.push_str(&format!("{hours}h"));
    }
    if minutes > 0 {
        out.push_str(&format!("{minutes}m"));
    }
    if seconds > 0 || fraction > 0 {
        let secs = seconds as f64 + f64::from(fraction) / 1e9;
        out.push_str(&trim_fraction(secs, "s"));
    }
    out
}

fn trim_fraction(value: f64, unit: &str) -> String {
    let text = format!("{value:.9}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    format!("{text}{unit}")
}

impl Serialize for Duration {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&format_duration(self.0))
    }
}

impl<'de> Deserialize<'de> for Duration {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct DurationVisitor;

        impl Visitor<'_> for DurationVisitor {
            type Value = Duration;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a duration such as \"5s\", \"300ms\" or a number of seconds")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Duration, E> {
                parse_duration(value).map(Duration).map_err(E::custom)
            }

            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Duration, E> {
                Ok(Duration::from_secs(value))
            }

            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Duration, E> {
                u64::try_from(value).map(Duration::from_secs).map_err(|_| E::custom(format!("invalid duration {value}: negative")))
            }

            fn visit_f64<E: de::Error>(self, value: f64) -> Result<Duration, E> {
                if value.is_finite() && value >= 0.0 {
                    Ok(Duration(std::time::Duration::from_secs_f64(value)))
                } else {
                    Err(E::custom(format!("invalid duration {value}")))
                }
            }
        }

        deserializer.deserialize_any(DurationVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration as Std;

    #[test]
    fn parses_go_duration_syntax() {
        assert_eq!(parse_duration("5s"), Ok(Std::from_secs(5)));
        assert_eq!(parse_duration("300ms"), Ok(Std::from_millis(300)));
        assert_eq!(parse_duration("1h2m3.5s"), Ok(Std::from_millis(3_723_500)));
        assert_eq!(parse_duration("1.5m"), Ok(Std::from_secs(90)));
        assert_eq!(parse_duration("250us"), Ok(Std::from_micros(250)));
        assert_eq!(parse_duration("10µs"), Ok(Std::from_micros(10)));
        assert_eq!(parse_duration("0"), Ok(Std::ZERO));
        for bad in ["", "5", "5x", "-1s", "s", ".s", "1s2"] {
            assert!(parse_duration(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn formats_compactly_and_round_trips() {
        let cases = [
            (Std::from_secs(5), "5s"),
            (Std::from_millis(300), "300ms"),
            (Std::from_secs(90), "1m30s"),
            (Std::from_secs(3600), "1h"),
            (Std::from_millis(1500), "1.5s"),
            (Std::ZERO, "0s"),
        ];
        for (duration, text) in cases {
            assert_eq!(format_duration(duration), text);
            assert_eq!(parse_duration(text), Ok(duration));
        }
    }

    #[test]
    fn deserializes_strings_and_integer_seconds() {
        #[derive(Deserialize)]
        struct Holder {
            a: Duration,
            b: Duration,
        }
        let holder: Holder = toml::from_str("a = \"2s\"\nb = 7").expect("parses");
        assert_eq!((holder.a.get(), holder.b.get()), (Std::from_secs(2), Std::from_secs(7)));
        assert!(toml::from_str::<Holder>("a = \"2\"\nb = 1").is_err());
    }
}
