use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use regex::Regex;
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct EnvVars(pub Vec<String>);

impl EnvVars {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn pairs(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|entry| entry.split_once('=').unwrap_or((entry.as_str(), "")))
    }
}

impl From<Vec<String>> for EnvVars {
    fn from(entries: Vec<String>) -> Self {
        Self(entries)
    }
}

impl Serialize for EnvVars {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (key, value) in self.pairs() {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for EnvVars {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct EnvVisitor;

        impl<'de> Visitor<'de> for EnvVisitor {
            type Value = EnvVars;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a table of KEY = value or a list of \"KEY=VALUE\" strings")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<EnvVars, A::Error> {
                let mut out = Vec::new();
                while let Some(entry) = seq.next_element::<String>()? {
                    out.push(entry);
                }
                Ok(EnvVars(out))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<EnvVars, A::Error> {
                let mut out = Vec::new();
                while let Some((key, value)) = map.next_entry::<String, Scalar>()? {
                    out.push(format!("{key}={}", value.0));
                }
                Ok(EnvVars(out))
            }

            fn visit_unit<E: de::Error>(self) -> Result<EnvVars, E> {
                Ok(EnvVars::default())
            }

            fn visit_none<E: de::Error>(self) -> Result<EnvVars, E> {
                Ok(EnvVars::default())
            }
        }

        deserializer.deserialize_any(EnvVisitor)
    }
}

struct Scalar(String);

impl<'de> Deserialize<'de> for Scalar {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ScalarVisitor;

        impl Visitor<'_> for ScalarVisitor {
            type Value = Scalar;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a scalar env value")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Scalar, E> {
                Ok(Scalar(value.to_owned()))
            }

            fn visit_bool<E: de::Error>(self, value: bool) -> Result<Scalar, E> {
                Ok(Scalar(value.to_string()))
            }

            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Scalar, E> {
                Ok(Scalar(value.to_string()))
            }

            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Scalar, E> {
                Ok(Scalar(value.to_string()))
            }

            fn visit_f64<E: de::Error>(self, value: f64) -> Result<Scalar, E> {
                Ok(Scalar(value.to_string()))
            }

            fn visit_unit<E: de::Error>(self) -> Result<Scalar, E> {
                Ok(Scalar(String::new()))
            }

            fn visit_none<E: de::Error>(self) -> Result<Scalar, E> {
                Ok(Scalar(String::new()))
            }
        }

        deserializer.deserialize_any(ScalarVisitor)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvLayer {
    pub name: String,
    pub vars: Vec<String>,
}

pub fn merge_env(layers: &[EnvLayer]) -> (Vec<String>, HashMap<String, String>) {
    let mut order: Vec<String> = Vec::new();
    let mut values: HashMap<String, String> = HashMap::new();
    let mut source: HashMap<String, String> = HashMap::new();
    for layer in layers {
        for entry in &layer.vars {
            let Some((key, value)) = entry.split_once('=').filter(|(key, _)| !key.is_empty()) else { continue };
            if !values.contains_key(key) {
                order.push(key.to_owned());
            }
            values.insert(key.to_owned(), value.to_owned());
            source.insert(key.to_owned(), layer.name.clone());
        }
    }
    let merged = order.into_iter().map(|key| format!("{key}={}", values[&key])).collect();
    (merged, source)
}

pub fn parse_env_text(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            let key = key.trim();
            if key.is_empty() {
                return None;
            }
            let value = value.trim();
            let unquoted = if value.len() >= 2
                && ((value.starts_with('"') && value.ends_with('"')) || (value.starts_with('\'') && value.ends_with('\'')))
            {
                &value[1..value.len() - 1]
            } else {
                value
            };
            Some(format!("{key}={unquoted}"))
        })
        .collect()
}

pub fn parse_env_file(path: &Path) -> std::io::Result<Vec<String>> {
    Ok(parse_env_text(&std::fs::read_to_string(path)?))
}

pub fn parse_nul_env(data: &[u8]) -> Vec<String> {
    data.split(|byte| *byte == 0)
        .filter(|chunk| !chunk.is_empty())
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .filter(|entry| entry.find('=').is_some_and(|eq| eq > 0))
        .collect()
}

pub fn capture_shell_env(shell: &str, timeout: Duration) -> Result<Vec<String>, String> {
    let shell = if shell.is_empty() { "/bin/sh" } else { shell };
    let timeout = if timeout.is_zero() { Duration::from_secs(3) } else { timeout };
    let mut child = Command::new(shell)
        .args(["-lic", "env -0"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("capture shell env: {err}"))?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("capture shell env: {shell} did not finish within {timeout:?}"));
            }
        }
    }
    let output = child.wait_with_output().map_err(|err| format!("capture shell env: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            format!("capture shell env: {}", output.status)
        } else {
            format!("capture shell env: {}: {stderr}", output.status)
        });
    }
    Ok(parse_nul_env(&output.stdout))
}

static SECRET_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(secret|token|password|passwd|credential|api[_-]?key|access[_-]?key|private[_-]?key|auth[_-]?token)")
        .unwrap_or_else(|err| panic!("secret key pattern: {err}"))
});

pub fn is_secret_key(key: &str) -> bool {
    SECRET_KEY.is_match(key)
}

pub fn redact_env(vars: &[String], reveal: bool) -> (Vec<String>, usize) {
    if reveal {
        return (vars.to_vec(), 0);
    }
    let mut hidden = 0;
    let out = vars
        .iter()
        .map(|entry| match entry.split_once('=') {
            Some((key, _)) if !key.is_empty() && is_secret_key(key) => {
                hidden += 1;
                format!("{key}=***")
            }
            _ => entry.clone(),
        })
        .collect();
    (out, hidden)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer(name: &str, vars: &[&str]) -> EnvLayer {
        EnvLayer { name: name.into(), vars: vars.iter().map(|v| (*v).to_owned()).collect() }
    }

    #[test]
    fn later_layers_win_and_order_is_first_seen() {
        let (merged, source) = merge_env(&[layer("shell", &["A=1", "B=2", "=bad", "nokey"]), layer("app", &["B=3", "C=4"])]);
        assert_eq!(merged, ["A=1", "B=3", "C=4"]);
        assert_eq!(source["B"], "app");
        assert_eq!(source["A"], "shell");
    }

    #[test]
    fn dotenv_parsing() {
        let parsed = parse_env_text("# comment\nA=1\n  B = \"two words\" \nC='x'\nD=\nnoequals\n=empty\nE=a=b\n");
        assert_eq!(parsed, ["A=1", "B=two words", "C=x", "D=", "E=a=b"]);
    }

    #[test]
    fn nul_env_parsing() {
        assert_eq!(parse_nul_env(b"A=1\0B=2\0junk\0=x\0\0"), ["A=1", "B=2"]);
    }

    #[test]
    fn secrets_are_redacted_unless_revealed() {
        let vars = vec!["API_KEY=abc".to_owned(), "PORT=80".to_owned(), "DB_PASSWORD=x".to_owned(), "github_token=t".to_owned()];
        let (redacted, hidden) = redact_env(&vars, false);
        assert_eq!(redacted, ["API_KEY=***", "PORT=80", "DB_PASSWORD=***", "github_token=***"]);
        assert_eq!(hidden, 3);
        assert_eq!(redact_env(&vars, true).0, vars);
    }

    #[test]
    fn env_vars_accept_tables_and_lists_and_emit_tables() {
        #[derive(Deserialize, Serialize)]
        struct Holder {
            env: EnvVars,
        }
        let table: Holder = toml::from_str("env = { PORT = 4000, DEBUG = true, NAME = \"x\" }").expect("table");
        assert_eq!(table.env.0, ["PORT=4000", "DEBUG=true", "NAME=x"]);
        let list: Holder = toml::from_str("env = [\"A=1\", \"B=2\"]").expect("list");
        assert_eq!(list.env.0, ["A=1", "B=2"]);
        let text = toml::to_string(&list).expect("serializes");
        assert!(text.contains("A = \"1\""), "{text}");
    }

    #[cfg(unix)]
    #[test]
    fn captures_a_login_shell_environment() {
        let vars = capture_shell_env("/bin/sh", Duration::from_secs(10)).expect("captures");
        assert!(vars.iter().any(|entry| entry.starts_with("PATH=")));
    }
}
