//! Время в форматах .NET. Это нужно для совместимости данных:
//! - в `identity.db` метки времени хранятся строками `DateTime.UtcNow.ToString("O")`
//!   (`2026-11-17T12:00:00.1234567Z`), и SQL сравнивает их как строки. Поэтому Rust
//!   пишет ровно тот же формат: семь знаков дробной части и `Z`;
//! - System.Text.Json пишет даты без хвостовых нулей дробной части, а `default(DateTime)`
//!   выглядит как `0001-01-01T00:00:00` без зоны.

use chrono::{DateTime, Datelike, NaiveDateTime, SecondsFormat, TimeZone, Timelike, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Текущее время в формате `"O"` — для записи в identity.db.
pub fn now_o() -> String {
    format_o(Utc::now())
}

pub fn format_o(t: DateTime<Utc>) -> String {
    // .NET: 7 знаков (тики по 100 нс)
    let ticks = t.nanosecond() / 100 % 10_000_000;
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:07}Z", t.year(), t.month(), t.day(), t.hour(), t.minute(), t.second(), ticks)
}

/// Разбор строки даты так, как это делает .NET с RoundtripKind: со смещением, с `Z`
/// или без зоны (тогда считаем UTC — сервер пишет только UTC).
pub fn parse_any(text: &str) -> Option<DateTime<Utc>> {
    let s = text.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Some(t.with_timezone(&Utc));
    }
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M"] {
        if let Ok(n) = NaiveDateTime::parse_from_str(s, fmt) {
            return Some(Utc.from_utc_datetime(&n));
        }
    }
    // «2026-11-17T12:00:00.1234567+03:00» с дробью длиннее 9 знаков chrono не берёт — режем
    None
}

/// Дата .NET в JSON: `default(DateTime)` тоже значение (у черновиков PublishedAt = 0001-01-01).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NetDate(pub DateTime<Utc>);

impl NetDate {
    pub fn min() -> NetDate {
        NetDate(Utc.with_ymd_and_hms(1, 1, 1, 0, 0, 0).unwrap())
    }
    pub fn now() -> NetDate {
        NetDate(Utc::now())
    }
    pub fn is_default(&self) -> bool {
        *self == NetDate::min()
    }
}

impl Default for NetDate {
    fn default() -> Self {
        NetDate::min()
    }
}

/// Запись даты так же, как System.Text.Json: без хвостовых нулей дробной части.
pub fn format_json(t: DateTime<Utc>) -> String {
    if t == NetDate::min().0 {
        return "0001-01-01T00:00:00".into();
    }
    let ticks = t.nanosecond() / 100 % 10_000_000;
    let base = t.to_rfc3339_opts(SecondsFormat::Secs, true); // ...:SSZ
    if ticks == 0 {
        return base;
    }
    let frac = format!("{ticks:07}");
    let frac = frac.trim_end_matches('0');
    format!("{}.{}Z", &base[..base.len() - 1], frac)
}

impl Serialize for NetDate {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&format_json(self.0))
    }
}

impl<'de> Deserialize<'de> for NetDate {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        parse_any(&text).map(NetDate).ok_or_else(|| serde::de::Error::custom(format!("дата не разбирается: {text}")))
    }
}

/// Сериализация `Option<DateTime<Utc>>` в формате System.Text.Json.
pub mod opt_json {
    use super::*;
    pub fn serialize<S: Serializer>(v: &Option<DateTime<Utc>>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(t) => s.serialize_str(&format_json(*t)),
            None => s.serialize_none(),
        }
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<DateTime<Utc>>, D::Error> {
        let v: Option<String> = Option::deserialize(d)?;
        match v {
            None => Ok(None),
            Some(s) if s.trim().is_empty() => Ok(None),
            Some(s) => parse_any(&s).map(Some).ok_or_else(|| serde::de::Error::custom(format!("дата не разбирается: {s}"))),
        }
    }
}

/// Сериализация `DateTime<Utc>` в формате System.Text.Json.
pub mod json {
    use super::*;
    pub fn serialize<S: Serializer>(v: &DateTime<Utc>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&format_json(*v))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<DateTime<Utc>, D::Error> {
        let s = String::deserialize(d)?;
        parse_any(&s).ok_or_else(|| serde::de::Error::custom(format!("дата не разбирается: {s}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn o_format_matches_dotnet() {
        let t = Utc.with_ymd_and_hms(2026, 11, 17, 9, 5, 3).unwrap() + chrono::Duration::nanoseconds(123_456_700);
        assert_eq!(format_o(t), "2026-11-17T09:05:03.1234567Z");
        let whole = Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap();
        assert_eq!(format_o(whole), "2026-01-02T03:04:05.0000000Z");
        // Строки сравниваются в SQL лексикографически: порядок строк = порядок времени
        assert!(format_o(whole) < format_o(t));
    }

    #[test]
    fn json_format_matches_system_text_json() {
        let t = Utc.with_ymd_and_hms(2026, 10, 30, 16, 37, 22).unwrap() + chrono::Duration::nanoseconds(863_512_400);
        assert_eq!(format_json(t), "2026-10-30T16:37:22.8635124Z");
        let half = Utc.with_ymd_and_hms(2024, 3, 15, 10, 0, 0).unwrap() + chrono::Duration::milliseconds(500);
        assert_eq!(format_json(half), "2024-03-15T10:00:00.5Z");
        assert_eq!(format_json(Utc.with_ymd_and_hms(2024, 3, 15, 10, 0, 0).unwrap()), "2024-03-15T10:00:00Z");
        assert_eq!(format_json(NetDate::min().0), "0001-01-01T00:00:00");
    }

    #[test]
    fn parses_all_dotnet_shapes() {
        for s in ["2026-10-30T16:37:22.8635124Z", "2024-03-15T10:00:00Z", "2024-03-15T10:00:00", "0001-01-01T00:00:00", "2026-11-17T15:00:00+03:00"] {
            assert!(parse_any(s).is_some(), "{s}");
        }
        assert_eq!(parse_any("2026-11-17T15:00:00+03:00").unwrap(), Utc.with_ymd_and_hms(2026, 11, 17, 12, 0, 0).unwrap());
        assert!(NetDate(parse_any("0001-01-01T00:00:00").unwrap()).is_default());
        assert!(parse_any("вчера").is_none());
    }
}
