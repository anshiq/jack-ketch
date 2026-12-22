use std::time::Duration;

use jk_store::Store;

pub fn parse_retention(text: &str) -> Result<Duration, String> {
    let text = text.trim();
    if let Some(days) = text.strip_suffix('d') {
        return days
            .parse::<u64>()
            .ok()
            .filter(|d| *d > 0)
            .map(|d| Duration::from_secs(d * 86_400))
            .ok_or_else(|| format!("invalid duration {text:?}"));
    }
    jk_config::parse_duration(text).ok().filter(|d| !d.is_zero()).ok_or_else(|| format!("invalid duration {text:?}"))
}

pub fn setting_string(store: &Store, key: &str, fallback: &str) -> String {
    match store.setting(key) {
        Ok(Some(raw)) => serde_json::from_str::<String>(&raw).unwrap_or(raw),
        _ => fallback.to_owned(),
    }
}

pub fn setting_bool(store: &Store, key: &str, fallback: bool) -> bool {
    let Ok(Some(raw)) = store.setting(key) else { return fallback };
    if let Ok(flag) = serde_json::from_str::<bool>(&raw) {
        return flag;
    }
    match serde_json::from_str::<String>(&raw) {
        Ok(text) => text == "true",
        Err(_) => fallback,
    }
}

pub fn string_list(store: &Store, key: &str) -> Vec<String> {
    store.setting(key).ok().flatten().and_then(|raw| serde_json::from_str(&raw).ok()).unwrap_or_default()
}

pub fn put_string_list(store: &Store, key: &str, mut list: Vec<String>) -> Result<(), String> {
    if list.len() > 500 {
        list.drain(..list.len() - 500);
    }
    let json = serde_json::to_string(&list).map_err(|err| err.to_string())?;
    store.set_setting(key, &json).map_err(|err| err.to_string())
}

pub fn add_to_list(store: &Store, key: &str, value: &str) -> Result<(), String> {
    let mut list = string_list(store, key);
    if list.iter().any(|item| item == value) {
        return Ok(());
    }
    list.push(value.to_owned());
    put_string_list(store, key, list)
}

pub fn event_retention(store: &Store) -> Duration {
    parse_retention(&setting_string(store, "retention", "30d")).unwrap_or(Duration::from_secs(30 * 86_400))
}

pub fn idle_exit(store: &Store) -> Option<Duration> {
    match setting_string(store, "idle_exit", "never").as_str() {
        "" | "never" => None,
        other => parse_retention(other).ok(),
    }
}

pub fn log_level(store: &Store) -> tracing::Level {
    match setting_string(store, "log_level", "info").as_str() {
        "debug" => tracing::Level::DEBUG,
        "warn" => tracing::Level::WARN,
        "error" => tracing::Level::ERROR,
        _ => tracing::Level::INFO,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_read_json_and_raw_values() {
        let store = Store::open_in_memory().expect("store");
        assert_eq!(parse_retention("7d"), Ok(Duration::from_secs(7 * 86_400)));
        assert_eq!(parse_retention("90m"), Ok(Duration::from_secs(5400)));
        assert!(parse_retention("0d").is_err() && parse_retention("soon").is_err());
        assert_eq!(event_retention(&store), Duration::from_secs(30 * 86_400));
        store.set_setting("retention", "\"2d\"").expect("set");
        assert_eq!(event_retention(&store), Duration::from_secs(2 * 86_400));
        assert_eq!(idle_exit(&store), None);
        store.set_setting("idle_exit", "\"30m\"").expect("set");
        assert_eq!(idle_exit(&store), Some(Duration::from_secs(1800)));
        store.set_setting("suggest_saving_runs", "\"false\"").expect("set");
        assert!(!setting_bool(&store, "suggest_saving_runs", true));
        add_to_list(&store, "k", "a").expect("add");
        add_to_list(&store, "k", "a").expect("dup");
        assert_eq!(string_list(&store, "k"), ["a"]);
        store.set_setting("log_level", "\"debug\"").expect("set");
        assert_eq!(log_level(&store), tracing::Level::DEBUG);
    }
}
