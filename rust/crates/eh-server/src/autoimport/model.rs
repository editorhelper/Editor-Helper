//! Состояние автоимпорта в `autoimport.json`: до какого сообщения канал просмотрен,
//! известные сообщения, найденные ресурсы и их судьба, журнал запусков. Файл переживает
//! перезапуск сервера: обход продолжается с того же места, обработанное не повторяется.
//! Время — Unix-секунды.

use serde::{Deserialize, Serialize};

use crate::storage::PackageFile;
use crate::telegram::posts::ChannelMessage;

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Что стало с найденным ресурсом.
pub mod status {
    /// Найден, ждёт анализа.
    pub const NEW: &str = "new";
    /// Многотомный архив без части томов: ждём, пока дозагрузятся.
    pub const WAITING: &str = "waiting";
    /// Создана карточка или версия (черновик / «не проверено»).
    pub const IMPORTED: &str = "imported";
    /// Файлы уже были в каталоге до автоимпорта: карточку не трогаем.
    pub const LINKED: &str = "linked";
    /// Те же файлы, что у другого ресурса.
    pub const DUPLICATE: &str = "duplicate";
    /// Активатор, кряк, файл лицензии или опасный файл: в каталог не попадает.
    pub const BLOCKED: &str = "blocked";
    /// Временная ошибка: повтор позже.
    pub const RETRY: &str = "retry";
    /// Повторы исчерпаны — нужен ручной перезапуск анализа.
    pub const FAILED: &str = "failed";
    /// Сообщения удалены из канала.
    pub const REMOVED: &str = "removed";

    pub fn title(s: &str) -> &'static str {
        match s {
            NEW => "Ждёт анализа",
            WAITING => "Ждёт остальные части",
            IMPORTED => "Карточка подготовлена",
            LINKED => "Уже в каталоге",
            DUPLICATE => "Повтор",
            BLOCKED => "Не импортируется",
            RETRY => "Ошибка, будет повтор",
            FAILED => "Ошибка анализа",
            REMOVED => "Удалён из канала",
            _ => "—",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Excluded {
    pub name: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct HistoryEvent {
    pub at: i64,
    pub event: String,
}

/// Что известно об архиве (без распаковки).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ArchiveSummary {
    pub format: String,
    pub volumes: usize,
    pub entries: usize,
    pub files: usize,
    pub unpacked_bytes: u64,
    pub complete: bool,
    pub encrypted: bool,
    pub solid: bool,
    /// Исполняемые файлы и файлы плагинов внутри (до 60 имён).
    pub notable: Vec<String>,
    pub problems: Vec<String>,
    /// Сколько запросов и байтов ушло на чтение заголовков.
    pub requests: u32,
    pub read_bytes: u64,
}

/// Результат полной проверки загрузки.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct VerifyRecord {
    pub at: i64,
    pub ok: bool,
    /// Файл скачан целиком потоком (на диск сервера не сохраняется).
    pub bytes: u64,
    pub seconds: u64,
    pub files: Vec<VerifiedFile>,
    /// Сколько контрольных сумм RAR/ZIP сошлось и сколько проверить без распаковки нельзя.
    pub crc_checked: u32,
    pub crc_failed: u32,
    pub crc_unverifiable: u32,
    pub error: Option<String>,
    /// Загрузку оборвала сеть или Telegram, а не содержимое файла: стоит повторить позже.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub transient: bool,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct VerifiedFile {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Item {
    /// «c:<канал>/<номер сообщения первого файла>» — устойчиво и уникально.
    pub key: String,
    pub message_ids: Vec<i32>,
    pub post_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grouped_id: Option<i64>,
    pub files: Vec<PackageFile>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub excluded: Vec<Excluded>,
    pub text: String,
    /// Подсказка версии, когда альбом разделён на несколько сборок.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product_hint: Option<String>,
    pub fingerprint: String,
    pub date: i64,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package_id: Option<String>,
    pub card_created: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duplicate_of: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detection: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub review: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archive: Option<ArchiveSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verify: Option<VerifyRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub attempts: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_retry_at: Option<i64>,
    pub first_seen_at: i64,
    pub updated_at: i64,
    /// Владелец попросил разобрать заново (поля, исправленные вручную, остаются).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reanalyze: bool,
    /// Владелец попросил полную проверку загрузки, даже большого файла.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub verify_requested: bool,
    /// Сколько раз подряд проверка загрузки обрывалась по сети (для автоповтора).
    #[serde(skip_serializing_if = "is_zero")]
    pub verify_attempts: u32,
    pub history: Vec<HistoryEvent>,
}

impl Item {
    pub fn log(&mut self, at: i64, event: impl Into<String>) {
        self.history.push(HistoryEvent { at, event: event.into() });
        if self.history.len() > 25 {
            let cut = self.history.len() - 25;
            self.history.drain(..cut);
        }
    }
    pub fn size(&self) -> u64 {
        self.files.iter().map(|f| f.size_bytes.max(0) as u64).sum()
    }
}

/// Один запуск синхронизации.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct RunRecord {
    pub started_at: i64,
    pub finished_at: i64,
    /// timer, manual, channel-post, startup.
    pub trigger: String,
    pub scanned: u32,
    pub new_messages: u32,
    pub new_items: u32,
    pub analyzed: u32,
    pub cards_created: u32,
    pub versions_added: u32,
    pub verified: u32,
    pub errors: u32,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct AutoImportState {
    /// Ключ канала («c:…» или «@…»), который просматривается.
    pub channel: Option<String>,
    /// Последнее существующее сообщение, до которого канал просмотрен.
    pub scanned_to: i32,
    pub messages: Vec<ChannelMessage>,
    pub items: Vec<Item>,
    pub runs: Vec<RunRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_success_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_revalidate_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Telegram попросил подождать (FLOOD_WAIT): раньше этого времени не обращаемся.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pause_until: Option<i64>,
}

impl AutoImportState {
    pub fn item(&self, key: &str) -> Option<&Item> {
        self.items.iter().find(|i| i.key == key)
    }
    pub fn item_mut(&mut self, key: &str) -> Option<&mut Item> {
        self.items.iter_mut().find(|i| i.key == key)
    }
    pub fn push_run(&mut self, run: RunRecord) {
        self.runs.push(run);
        if self.runs.len() > 40 {
            let cut = self.runs.len() - 40;
            self.runs.drain(..cut);
        }
    }
}

/// Текст сообщения в состоянии — не длиннее этого.
pub const MAX_TEXT: usize = 4000;

pub fn clip(text: &str) -> String {
    if text.chars().count() <= MAX_TEXT {
        text.to_string()
    } else {
        text.chars().take(MAX_TEXT).collect()
    }
}
