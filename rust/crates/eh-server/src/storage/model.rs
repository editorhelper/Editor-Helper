//! Модели каталога в том виде, в каком они лежат в `catalog.json` и `discovered.json`.
//! Значения по умолчанию совпадают с инициализаторами C#-классов: старый и новый сервер
//! одинаково понимают поля, которых нет в файле. Неизвестные поля сохраняются в `extra`
//! и записываются обратно, поэтому откат на старую версию ничего не теряет.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::json_ci::null_default;
use crate::time::NetDate;

fn d_other() -> String {
    "Other".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ResourceRecord {
    #[serde(deserialize_with = "null_default")]
    pub id: String,
    #[serde(deserialize_with = "null_default")]
    pub slug: String,
    #[serde(deserialize_with = "null_default")]
    pub title: String,
    #[serde(deserialize_with = "null_default")]
    pub description: String,
    pub long_description: Option<String>,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(deserialize_with = "null_default")]
    pub application: String,
    #[serde(deserialize_with = "null_default")]
    pub category: String,
    pub version: String,
    pub author: Option<String>,
    #[serde(deserialize_with = "null_default")]
    pub tags: Vec<String>,
    #[serde(deserialize_with = "null_default")]
    pub supported_versions: Vec<String>,
    pub file_name: Option<String>,
    pub file_size: i64,
    pub installation_type: String,
    pub published_at: NetDate,
    pub updated_at: NetDate,
    pub is_featured: bool,
    pub is_free: bool,
    pub checksum: Option<String>,
    /// draft, published, private (только Owner), scheduled, hidden.
    pub status: String,
    #[serde(with = "crate::time::opt_json")]
    pub scheduled_at: Option<chrono::DateTime<chrono::Utc>>,
    pub schedule_error: Option<String>,
    pub documentation_url: Option<String>,
    #[serde(deserialize_with = "null_default")]
    pub links: Vec<ResourceLink>,
    #[serde(deserialize_with = "null_default")]
    pub source: FileSourceRef,
    pub package: Option<InstallPackage>,
    #[serde(deserialize_with = "null_default")]
    pub extra_packages: Vec<InstallPackage>,
    pub banner: Option<FileSourceRef>,
    pub note: Option<String>,
    /// Английские тексты карточки; основные поля — на языке владельца (русский).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub en: Option<ResourceTexts>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Тексты карточки на втором языке. Пустое поле — перевода нет.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ResourceTexts {
    #[serde(deserialize_with = "null_default")]
    pub description: String,
    pub long_description: Option<String>,
    #[serde(deserialize_with = "null_default")]
    pub category: String,
    pub author: Option<String>,
    #[serde(deserialize_with = "null_default")]
    pub tags: Vec<String>,
    /// Поля, перевод которых вписал владелец: автоматически они не заменяются.
    #[serde(deserialize_with = "null_default", skip_serializing_if = "OwnerMarks::is_empty")]
    pub owner: OwnerMarks,
}

/// Отпечаток русского текста поля на момент, когда владелец вписал перевод: текст
/// изменился — перевод устарел.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct OwnerMarks {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub long_description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<String>,
}

impl OwnerMarks {
    pub fn is_empty(&self) -> bool {
        *self == OwnerMarks::default()
    }
}

impl Default for ResourceRecord {
    fn default() -> Self {
        ResourceRecord {
            id: String::new(),
            slug: String::new(),
            title: String::new(),
            description: String::new(),
            long_description: None,
            kind: d_other(),
            application: String::new(),
            category: String::new(),
            version: "1.0.0".into(),
            author: None,
            tags: vec![],
            supported_versions: vec![],
            file_name: None,
            file_size: 0,
            installation_type: "Manual".into(),
            published_at: NetDate::min(),
            updated_at: NetDate::min(),
            is_featured: false,
            is_free: true,
            checksum: None,
            status: "draft".into(),
            scheduled_at: None,
            schedule_error: None,
            documentation_url: None,
            links: vec![],
            source: FileSourceRef::default(),
            package: None,
            extra_packages: vec![],
            banner: None,
            note: None,
            en: None,
            extra: Map::new(),
        }
    }
}

impl ResourceRecord {
    pub fn visible_in_catalog(&self, owner: bool) -> bool {
        self.status == "published" || (owner && self.status == "private")
    }

    /// Все пакеты карточки: основной и дополнительные.
    pub fn all_packages(&self) -> Vec<&InstallPackage> {
        match &self.package {
            None => vec![],
            Some(p) => std::iter::once(p).chain(self.extra_packages.iter()).collect(),
        }
    }

    pub fn all_packages_mut(&mut self) -> Vec<&mut InstallPackage> {
        match &mut self.package {
            None => vec![],
            Some(p) => std::iter::once(p).chain(self.extra_packages.iter_mut()).collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ResourceLink {
    #[serde(deserialize_with = "null_default")]
    pub label: String,
    #[serde(deserialize_with = "null_default")]
    pub url: String,
    /// Подпись на английском.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label_en: Option<String>,
}

/// Ссылка на файл: telegram (документ в канале), http (внешняя ссылка), local (файл сервера).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct FileSourceRef {
    pub kind: String,
    pub telegram_file_id: Option<String>,
    pub telegram_file_unique_id: Option<String>,
    pub telegram_message_id: Option<i64>,
    pub telegram_chat_id: Option<String>,
    pub external_url: Option<String>,
    pub local_path: Option<String>,
    pub file_name: Option<String>,
    pub size_bytes: i64,
    pub sha256: Option<String>,
    pub added_at: NetDate,
    pub last_error: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for FileSourceRef {
    fn default() -> Self {
        FileSourceRef {
            kind: "local".into(),
            telegram_file_id: None,
            telegram_file_unique_id: None,
            telegram_message_id: None,
            telegram_chat_id: None,
            external_url: None,
            local_path: None,
            file_name: None,
            size_bytes: 0,
            sha256: None,
            added_at: NetDate::now(),
            last_error: None,
            extra: Map::new(),
        }
    }
}

/// Установка программы или плагина из поста Telegram.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct InstallPackage {
    #[serde(deserialize_with = "null_default")]
    pub id: String,
    pub version: Option<String>,
    #[serde(deserialize_with = "null_default")]
    pub post_url: String,
    pub mode: String,
    pub installer_path: Option<String>,
    #[serde(deserialize_with = "null_default")]
    pub detection: InstallDetection,
    #[serde(deserialize_with = "null_default")]
    pub files: Vec<PackageFile>,
    #[serde(with = "crate::time::opt_json")]
    pub resolved_at: Option<chrono::DateTime<chrono::Utc>>,
    pub last_error: Option<String>,
    /// Способ установки: installer, portable, copy, manual. None — старый пакет (установщик).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// Главный EXE portable-версии внутри распакованной папки.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portable_exe: Option<String>,
    /// Папка редактора для плагина или скрипта.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<eh_shared::install_recipe::PluginTarget>,
    /// Тип сборки и автор (определены автоматически или исправлены вручную).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build: Option<eh_shared::build_info::BuildInfo>,
    /// Какой проверкой подтверждается установка (files, portable, uninstall, exe, registry, none).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detection_strategy: Option<String>,
    /// Поля, требующие проверки владельцем.
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "null_default")]
    pub review: Vec<eh_shared::install_recipe::ReviewItem>,
    /// Поля, исправленные вручную: повторный импорт их не перезаписывает.
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "null_default")]
    pub locked: Vec<String>,
    /// Импортирована автоматически и ещё не проверена: в публичный каталог не попадает.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "null_default")]
    pub notes: Vec<String>,
    /// Заголовок поста на момент импорта.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_title: Option<String>,
    /// Параметры командной строки установщика (задаёт владелец; например, сервер загрузки).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installer_args: Option<String>,
    /// Метаданные установщика (компания, копирайт, подписант) — снимаются без скачивания файла.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installer_meta: Option<eh_shared::pe_meta::InstallerMeta>,
    /// Заметные файлы внутри архивов (установщики, файлы плагинов) — по заголовкам архива,
    /// без распаковки. По ним повторный анализ находит путь установщика.
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "null_default")]
    pub inner_files: Vec<String>,
    /// Только эти документы поста (Id): альбом разделён на несколько версий.
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "null_default")]
    pub file_filter: Vec<i64>,
    /// Нужная программа этой версии: нет — как у карточки, «none» — не нужна, иначе —
    /// название редактора (Sapphire PS — «Photoshop»). Старые карточки без поля — как у карточки.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for InstallPackage {
    fn default() -> Self {
        InstallPackage {
            id: String::new(),
            version: None,
            post_url: String::new(),
            mode: "auto".into(),
            installer_path: None,
            detection: InstallDetection::default(),
            files: vec![],
            resolved_at: None,
            last_error: None,
            method: None,
            portable_exe: None,
            target: None,
            build: None,
            detection_strategy: None,
            review: vec![],
            locked: vec![],
            pending: false,
            notes: vec![],
            post_title: None,
            installer_args: None,
            installer_meta: None,
            inner_files: vec![],
            file_filter: vec![],
            host: None,
            extra: Map::new(),
        }
    }
}

impl InstallPackage {
    pub fn is_locked(&self, field: &str) -> bool {
        self.locked.iter().any(|f| f.eq_ignore_ascii_case(field))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct PackageFile {
    #[serde(deserialize_with = "null_default")]
    pub name: String,
    pub size_bytes: i64,
    pub message_id: i64,
    pub chat_id: Option<String>,
    pub document_id: i64,
    /// SHA-256, посчитанный сервером при полной проверке загрузки: клиент сверяет скачанное.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// Признаки установленной программы. Достаточно одного выполненного.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct InstallDetection {
    pub exe_path: Option<String>,
    pub uninstall_name: Option<String>,
    pub registry_key: Option<String>,
    pub registry_value: Option<String>,
    pub min_version: Option<String>,
    /// Версия ниже этой (не включительно): отличает 2020 от 2024 по номеру сборки.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_version: Option<String>,
    /// Файлы, которые все должны быть на месте (плагины; %переменные% раскрываются).
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "null_default")]
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct CatalogData {
    pub version: String,
    pub last_updated: NetDate,
    #[serde(deserialize_with = "null_default")]
    pub resources: Vec<ResourceRecord>,
}

impl Default for CatalogData {
    fn default() -> Self {
        CatalogData { version: "1.0".into(), last_updated: NetDate::now(), resources: vec![] }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct DiscoveredData {
    #[serde(deserialize_with = "null_default")]
    pub documents: Vec<DiscoveredDocument>,
    pub last_update_id: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct DiscoveredDocument {
    #[serde(deserialize_with = "null_default")]
    pub file_id: String,
    #[serde(deserialize_with = "null_default")]
    pub file_unique_id: String,
    #[serde(deserialize_with = "null_default")]
    pub file_name: String,
    pub size_bytes: i64,
    pub message_id: i64,
    #[serde(deserialize_with = "null_default")]
    pub chat_id: String,
    pub message_link: Option<String>,
    pub seen_at: NetDate,
    pub bound_resource_id: Option<String>,
}

impl Default for DiscoveredDocument {
    fn default() -> Self {
        DiscoveredDocument {
            file_id: String::new(),
            file_unique_id: String::new(),
            file_name: String::new(),
            size_bytes: 0,
            message_id: 0,
            chat_id: String::new(),
            message_link: None,
            seen_at: NetDate::now(),
            bound_resource_id: None,
        }
    }
}
