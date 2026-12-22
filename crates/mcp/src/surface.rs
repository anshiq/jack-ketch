use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::{Map, Value};

#[derive(Deserialize)]
pub struct Surface {
    pub instructions: String,
    pub tools: Vec<Value>,
    pub core: Vec<String>,
    pub prompts: Vec<Value>,
    pub resources: Vec<Value>,
    pub templates: Vec<Value>,
}

static SURFACE: LazyLock<Surface> = LazyLock::new(|| match serde_json::from_str(include_str!("surface.json")) {
    Ok(surface) => surface,
    Err(err) => panic!("surface.json is invalid: {err}"),
});

pub fn surface() -> &'static Surface {
    &SURFACE
}

pub fn exposed(core: bool) -> impl Iterator<Item = &'static Value> {
    let surface = surface();
    surface.tools.iter().filter(move |tool| !core || surface.core.iter().any(|name| tool["name"] == name.as_str()))
}

pub fn find(name: &str, core: bool) -> Option<&'static Value> {
    exposed(core).find(|tool| tool["name"] == name)
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn allowed(schema: &Value) -> Vec<&str> {
    match &schema["type"] {
        Value::String(kind) => vec![kind.as_str()],
        Value::Array(kinds) => kinds.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

fn type_ok(kinds: &[&str], value: &Value) -> bool {
    let actual = type_name(value);
    kinds.is_empty() || kinds.contains(&actual) || (actual == "integer" && kinds.contains(&"number"))
}

fn check(schema: &Value, value: &Value, path: &str) -> Result<(), String> {
    let kinds = allowed(schema);
    if !type_ok(&kinds, value) {
        return Err(format!("validating {path}: type: {value} has type {:?}, want {:?}", type_name(value), kinds.join(" or ")));
    }
    if let Some(options) = schema["enum"].as_array()
        && !options.contains(value)
    {
        return Err(format!("validating {path}: enum: {value} does not equal any of {}", Value::Array(options.clone())));
    }
    match value {
        Value::Object(map) => {
            let props = schema["properties"].as_object();
            if let Some(required) = schema["required"].as_array() {
                let missing: Vec<&str> = required.iter().filter_map(Value::as_str).filter(|key| !map.contains_key(*key)).collect();
                if !missing.is_empty() {
                    return Err(format!("validating {path}: required: missing properties: {missing:?}"));
                }
            }
            if schema["additionalProperties"] == Value::Bool(false) {
                let extra: Vec<&str> = map.keys().map(String::as_str).filter(|key| props.is_none_or(|p| !p.contains_key(*key))).collect();
                if !extra.is_empty() {
                    return Err(format!("validating {path}: additionalProperties: unexpected additional properties {extra:?}"));
                }
            }
            for (key, item) in map {
                if let Some(sub) = props.and_then(|p| p.get(key)) {
                    check(sub, item, &format!("{path}.properties[{key:?}]"))?;
                }
            }
        }
        Value::Array(items) => {
            if let Some(sub) = schema.get("items") {
                for (index, item) in items.iter().enumerate() {
                    check(sub, item, &format!("{path}.items[{index}]"))?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

pub fn validate(tool: &Value, args: &Map<String, Value>) -> Result<(), String> {
    check(&tool["inputSchema"], &Value::Object(args.clone()), "root").map_err(|err| format!("validating \"arguments\": {err}"))
}

pub fn conform(schema: &Value, value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let props = schema["properties"].as_object();
            let closed = schema["additionalProperties"] == Value::Bool(false);
            let required: Vec<&str> =
                schema["required"].as_array().map(|r| r.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
            let mut out = Map::new();
            for (key, item) in map {
                match props.and_then(|p| p.get(&key)) {
                    Some(sub) => {
                        if item.is_null() && !type_ok(&allowed(sub), &item) {
                            if required.contains(&key.as_str()) {
                                out.insert(key, empty_of(sub));
                            }
                            continue;
                        }
                        out.insert(key, conform(sub, item));
                    }
                    None if closed => {}
                    None => {
                        out.insert(key, item);
                    }
                }
            }
            for key in required {
                if !out.contains_key(key)
                    && let Some(sub) = props.and_then(|p| p.get(key))
                {
                    out.insert(key.to_owned(), empty_of(sub));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => match schema.get("items") {
            Some(sub) => Value::Array(items.into_iter().map(|item| conform(sub, item)).collect()),
            None => Value::Array(items),
        },
        other => other,
    }
}

fn empty_of(schema: &Value) -> Value {
    let kinds = allowed(schema);
    if kinds.contains(&"null") {
        return Value::Null;
    }
    match kinds.first().copied().unwrap_or("null") {
        "array" => Value::Array(Vec::new()),
        "object" => Value::Object(Map::new()),
        "string" => Value::String(String::new()),
        "boolean" => Value::Bool(false),
        "integer" | "number" => Value::from(0),
        _ => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn surface_matches_the_agreed_tool_set() {
        let names: Vec<&str> = exposed(false).filter_map(|t| t["name"].as_str()).collect();
        assert_eq!(names.len(), 39);
        assert!(!names.contains(&"start_stack") && !names.contains(&"browser_console"));
        assert_eq!(exposed(true).count(), 20);
        let apply = find("apply_config", false).expect("apply_config");
        assert_eq!(apply["inputSchema"]["required"], json!(["toml"]));
        assert!(!surface().instructions.to_lowercase().contains("yaml"));
        assert!(!serde_json::to_string(&surface().tools).unwrap_or_default().contains("\"yaml\""));
    }

    #[test]
    fn validation_reports_missing_extra_and_wrong_types() {
        let tool = find("get_logs", false).expect("get_logs");
        let missing = validate(tool, &Map::new()).expect_err("missing");
        assert!(missing.contains("missing properties: [\"process_id\"]"), "{missing}");
        let extra = validate(tool, &json!({"process_id": "p", "nope": 1}).as_object().cloned().unwrap_or_default()).expect_err("extra");
        assert!(extra.contains("unexpected additional properties [\"nope\"]"), "{extra}");
        let typed = validate(tool, &json!({"process_id": 7}).as_object().cloned().unwrap_or_default()).expect_err("type");
        assert!(typed.contains("want \"string\""), "{typed}");
        assert!(validate(tool, &json!({"process_id": "p", "lines": 5}).as_object().cloned().unwrap_or_default()).is_ok());
    }

    #[test]
    fn conform_drops_unknown_keys_and_disallowed_nulls() {
        let schema = json!({"type": "object", "additionalProperties": false, "required": ["items"], "properties": {
            "name": {"type": "string"}, "items": {"type": "array", "items": {"type": "object", "additionalProperties": false, "properties": {"id": {"type": "string"}}}},
        }});
        let out = conform(&schema, json!({"name": null, "extra": 1, "items": [{"id": "a", "junk": true}]}));
        assert_eq!(out, json!({"items": [{"id": "a"}]}));
        assert_eq!(conform(&schema, json!({})), json!({"items": []}));
    }
}
