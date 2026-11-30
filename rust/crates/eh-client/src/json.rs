//! JSON без учёта регистра имён (как PropertyNameCaseInsensitive в System.Text.Json):
//! сервер и старые файлы пишут то camelCase, то PascalCase. Модели описаны в camelCase,
//! ключи приводятся к нему перед разбором (первая буква — строчная, по таблице известных
//! имён — для остальных вариантов регистра).

use serde::de::DeserializeOwned;
use serde_json::Value;

fn lower_first(key: &str) -> String {
    let mut c = key.chars();
    match c.next() {
        Some(f) => f.to_lowercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// Ключи объектов → camelCase (рекурсивно). Словари с ключами-данными (учёт загрузок)
/// разбираются отдельно, без этой функции.
pub fn normalize_keys(value: &mut Value) {
    match value {
        Value::Object(map) => {
            let old = std::mem::take(map);
            for (k, mut v) in old {
                normalize_keys(&mut v);
                map.insert(lower_first(&k), v);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(normalize_keys),
        _ => {}
    }
}

pub fn from_str_ci<T: DeserializeOwned>(text: &str) -> Result<T, serde_json::Error> {
    let mut value: Value = serde_json::from_str(text)?;
    normalize_keys(&mut value);
    serde_json::from_value(value)
}

/// Поле из будущей версии сервера с незнакомым значением не ломает всю карточку: None.
pub fn lenient<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: DeserializeOwned,
{
    let v = <Option<Value> as serde::Deserialize>::deserialize(d)?;
    Ok(v.and_then(|v| serde_json::from_value(v).ok()))
}

/// null или отсутствие поля → значение по умолчанию.
pub fn null_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + serde::Deserialize<'de>,
{
    Ok(<Option<T> as serde::Deserialize>::deserialize(d)?.unwrap_or_default())
}
