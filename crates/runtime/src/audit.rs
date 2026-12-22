use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

static SECRET_ARG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(secret|token|password|passwd|credential|api[_-]?key|access[_-]?key|private[_-]?key|auth[_-]?token)")
        .expect("valid pattern")
});

pub trait Auditor: Send + Sync {
    fn record(&self, tool: &str, args: Value, result: &str, caller: &str);
}

pub struct NoAudit;

impl Auditor for NoAudit {
    fn record(&self, _tool: &str, _args: Value, _result: &str, _caller: &str) {}
}

pub fn redact_args(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, value)| if SECRET_ARG.is_match(&key) { (key, Value::String("***".into())) } else { (key, redact_args(value)) })
                .collect::<Map<String, Value>>(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(redact_args).collect()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_arguments_are_masked_recursively() {
        let args = serde_json::json!({"process_id": "p1", "api_key": "k", "nested": [{"Password": "x", "keep": 1}]});
        assert_eq!(
            redact_args(args),
            serde_json::json!({"process_id": "p1", "api_key": "***", "nested": [{"Password": "***", "keep": 1}]})
        );
    }
}
