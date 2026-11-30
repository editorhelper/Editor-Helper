//! JSON без учёта регистра имён, как в System.Text.Json с PropertyNameCaseInsensitive.
//!
//! Файлы данных C#-сервер пишет в PascalCase (`"PublishedAt"`), API отвечает в camelCase,
//! а клиенты присылают что угодно. Модели Rust описаны в camelCase. Перед разбором имена
//! ключей приводятся к каноническому написанию по таблице известных полей. Значения
//! не трогаются: в моделях нет словарей, ключи которых были бы данными.

use std::collections::HashMap;
use std::sync::LazyLock;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{Map, Value};

/// Все имена полей моделей каталога, API и Telegram-ответов в каноническом виде.
const KNOWN: &[&str] = &[
    // карточка
    "id",
    "slug",
    "title",
    "description",
    "longDescription",
    "type",
    "application",
    "category",
    "version",
    "author",
    "tags",
    "supportedVersions",
    "fileName",
    "fileSize",
    "installationType",
    "publishedAt",
    "updatedAt",
    "isFeatured",
    "isFree",
    "checksum",
    "status",
    "scheduledAt",
    "scheduleError",
    "documentationUrl",
    "links",
    "source",
    "package",
    "packages",
    "extraPackages",
    "banner",
    "note",
    "label",
    "url",
    "kind",
    "thumbnail",
    "downloadUrl",
    // источник
    "telegramFileId",
    "telegramFileUniqueId",
    "telegramMessageId",
    "telegramChatId",
    "externalUrl",
    "localPath",
    "sizeBytes",
    "sha256",
    "addedAt",
    "lastError",
    // пакет
    "postUrl",
    "mode",
    "installerPath",
    "detection",
    "files",
    "resolvedAt",
    "name",
    "messageId",
    "chatId",
    "documentId",
    "exePath",
    "uninstallName",
    "registryKey",
    "registryValue",
    "minVersion",
    "refresh",
    // конфигурация установки и сведения о сборке
    "maxVersion",
    "method",
    "portableExe",
    "target",
    "versions",
    "build",
    "arch",
    "product",
    "buildNumber",
    "evidence",
    "uncertain",
    "findings",
    "file",
    "severity",
    "reason",
    "field",
    "review",
    "locked",
    "pending",
    "notes",
    "detectionStrategy",
    "postTitle",
    "installerMeta",
    "installerArgs",
    "copyright",
    "signer",
    "company",
    "posts",
    "resourceType",
    "cardId",
    "generated",
    // каталог и обнаруженные
    "lastUpdated",
    "resources",
    "documents",
    "lastUpdateId",
    "fileId",
    "fileUniqueId",
    "messageLink",
    "seenAt",
    "boundResourceId",
    // входные модели
    "requestId",
    "deviceId",
    "deviceLabel",
    "displayName",
    "telegramId",
    "code",
    "role",
    "blocked",
    "allowed",
    // состав архива, фильтр файлов версии, отметки автоимпорта в карточке
    "innerFiles",
    "fileFilter",
    "productKey",
    "coverIcon",
    "iconKey",
    "host",
    "iconOrigin",
    "iconSource",
    "autoimport",
    "key",
    "fingerprint",
    "created",
    "short",
    "long",
    // autoimport.json
    "channel",
    "scannedTo",
    "messages",
    "items",
    "runs",
    "lastRunAt",
    "lastSuccessAt",
    "lastRevalidateAt",
    "pauseUntil",
    "messageIds",
    "groupedId",
    "excluded",
    "text",
    "variant",
    "productHint",
    "date",
    "editDate",
    "hasPhoto",
    "cardTitle",
    "packageId",
    "cardCreated",
    "duplicateOf",
    "installer",
    "problems",
    "archive",
    "verify",
    "error",
    "attempts",
    "nextRetryAt",
    "firstSeenAt",
    "reanalyze",
    "verifyRequested",
    "verifyAttempts",
    "transient",
    "history",
    "at",
    "event",
    "format",
    "volumes",
    "entries",
    "unpackedBytes",
    "complete",
    "encrypted",
    "solid",
    "notable",
    "requests",
    "readBytes",
    "ok",
    "bytes",
    "seconds",
    "size",
    "crcChecked",
    "crcFailed",
    "crcUnverifiable",
    "startedAt",
    "finishedAt",
    "trigger",
    "scanned",
    "newMessages",
    "newItems",
    "analyzed",
    "cardsCreated",
    "versionsAdded",
    "verified",
    "errors",
    // управление раздачей обновлений (update-policy.json)
    "seq",
    "channels",
    "reports",
    "paused",
    "pauseReason",
    "stableVersion",
    "prepared",
    "active",
    "order",
    "scope",
    "testUsers",
    "startedBy",
    "actor",
    "action",
    "details",
    "userId",
    "orderId",
    "fromVersion",
    "toVersion",
    "targetVersion",
    "targetTag",
    "installerName",
    "installerSha256",
    "affected",
    "test",
    "stable",
    "beta",
];

static LOWER: LazyLock<HashMap<String, &'static str>> = LazyLock::new(|| KNOWN.iter().map(|k| (k.to_lowercase(), *k)).collect());

/// Приводит имена ключей к каноническим (рекурсивно). Неизвестные ключи остаются как есть.
pub fn normalize_keys(value: &mut Value) {
    match value {
        Value::Object(map) => {
            let old = std::mem::take(map);
            for (k, mut v) in old {
                normalize_keys(&mut v);
                let key = LOWER.get(&k.to_lowercase()).map(|s| s.to_string()).unwrap_or(k);
                map.insert(key, v);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(normalize_keys),
        _ => {}
    }
}

/// Разбор JSON без учёта регистра имён.
pub fn from_str_ci<T: DeserializeOwned>(text: &str) -> Result<T, serde_json::Error> {
    let mut value: Value = serde_json::from_str(text)?;
    normalize_keys(&mut value);
    serde_json::from_value(value)
}

pub fn from_slice_ci<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, serde_json::Error> {
    let mut value: Value = serde_json::from_slice(bytes)?;
    normalize_keys(&mut value);
    serde_json::from_value(value)
}

/// Запись для файлов данных: PascalCase и без null, как у C#-хранилища.
pub fn to_storage_string<T: Serialize>(data: &T) -> Result<String, serde_json::Error> {
    let mut value = serde_json::to_value(data)?;
    pascal_without_nulls(&mut value);
    serde_json::to_string_pretty(&value)
}

fn pascal_without_nulls(value: &mut Value) {
    match value {
        Value::Object(map) => {
            let old = std::mem::take(map);
            let mut out = Map::new();
            for (k, mut v) in old {
                if v.is_null() {
                    continue;
                }
                pascal_without_nulls(&mut v);
                out.insert(pascal(&k), v);
            }
            *map = out;
        }
        Value::Array(items) => items.iter_mut().for_each(pascal_without_nulls),
        _ => {}
    }
}

fn pascal(key: &str) -> String {
    let mut chars = key.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// Значение null или отсутствие поля превращается в значение по умолчанию: старые файлы
/// каталога содержат `"Tags": null`, а C#-модели такое допускали.
pub fn null_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + serde::Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

use serde::Deserialize;

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize, Serialize, Debug, Default)]
    #[serde(rename_all = "camelCase", default)]
    struct Probe {
        long_description: Option<String>,
        #[serde(deserialize_with = "null_default")]
        tags: Vec<String>,
        file_size: i64,
    }

    #[test]
    fn any_case_and_nulls() {
        let a: Probe = from_str_ci(r#"{"LongDescription":"x","Tags":null,"FILESIZE":5}"#).unwrap();
        assert_eq!(a.long_description.as_deref(), Some("x"));
        assert!(a.tags.is_empty());
        assert_eq!(a.file_size, 5);
        let b: Probe = from_str_ci(r#"{"longDescription":null,"tags":["a"]}"#).unwrap();
        assert_eq!(b.tags, vec!["a"]);
        let text = to_storage_string(&b).unwrap();
        assert!(text.contains("\"Tags\"") && !text.contains("LongDescription"), "{text}");
    }

    /// Всё, что сервер пишет в файлы данных, читается обратно без потерь: поле, которого нет
    /// в таблице KNOWN, после PascalCase не нашлось бы при чтении.
    #[test]
    fn storage_round_trip_of_new_models() {
        use crate::autoimport::model::*;
        use crate::storage::{InstallPackage, PackageFile, ResourceRecord};
        let mut record = ResourceRecord { id: "x".into(), ..Default::default() };
        record.extra.insert("productKey".into(), serde_json::json!("x"));
        record.extra.insert("autoimport".into(), serde_json::json!({ "created": true, "short": "a", "long": "b" }));
        record.package = Some(InstallPackage {
            inner_files: vec!["App/setup.exe".into()],
            file_filter: vec![7],
            files: vec![PackageFile { name: "a.rar".into(), sha256: Some("ff".into()), ..Default::default() }],
            ..Default::default()
        });
        let back: ResourceRecord = from_str_ci(&to_storage_string(&record).unwrap()).unwrap();
        assert_eq!(back, record);
        let state = AutoImportState {
            channel: Some("c:1".into()),
            scanned_to: 75,
            messages: vec![crate::telegram::posts::ChannelMessage { id: 3, grouped_id: Some(9), date: 5, edit_date: Some(6), text: "t".into(), files: vec![], has_photo: true }],
            items: vec![Item {
                key: "c:1/3".into(),
                message_ids: vec![3],
                status: status::IMPORTED.into(),
                archive: Some(ArchiveSummary { format: "rar5".into(), unpacked_bytes: 9, notable: vec!["a".into()], read_bytes: 1, requests: 2, ..Default::default() }),
                verify: Some(VerifyRecord { ok: true, crc_checked: 3, files: vec![VerifiedFile { name: "a".into(), size: 1, sha256: "f".into() }], ..Default::default() }),
                history: vec![HistoryEvent { at: 1, event: "e".into() }],
                excluded: vec![Excluded { name: "n".into(), reason: "r".into() }],
                next_retry_at: Some(4),
                card_created: true,
                verify_requested: true,
                ..Default::default()
            }],
            runs: vec![RunRecord { started_at: 1, new_items: 2, cards_created: 1, ok: true, ..Default::default() }],
            last_success_at: Some(8),
            ..Default::default()
        };
        let back: AutoImportState = from_str_ci(&to_storage_string(&state).unwrap()).unwrap();
        assert_eq!(back, state);
    }
}
