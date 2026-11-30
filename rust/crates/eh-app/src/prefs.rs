//! Настройки, которых нет у C#-клиента (например, «работать в трее»). Хранятся отдельным
//! файлом app-prefs.json, чтобы settings.json оставался совместимым в обе стороны.

use std::collections::BTreeMap;

fn path() -> std::path::PathBuf {
    eh_client::paths::user_data().join("app-prefs.json")
}

fn load() -> BTreeMap<String, serde_json::Value> {
    std::fs::read_to_string(path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

pub fn get_bool(key: &str, default: bool) -> bool {
    load().get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

pub fn set_bool(key: &str, value: bool) {
    set(key, serde_json::Value::Bool(value));
}

#[allow(dead_code)]
pub fn get_i64(key: &str) -> Option<i64> {
    load().get(key).and_then(|v| v.as_i64())
}

pub fn set_i64(key: &str, value: i64) {
    set(key, serde_json::Value::from(value));
}

fn set(key: &str, value: serde_json::Value) {
    let mut map = load();
    map.insert(key.to_string(), value);
    if let Ok(text) = serde_json::to_string_pretty(&map) {
        let _ = eh_client::safe_file::write_atomic(&path(), &text);
    }
}
