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
    "en",
    "labelEn",
    "owner",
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
    "componentPath",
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
