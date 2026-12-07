//! Модель ресурса каталога, как её отдаёт сервер (и как лежит в локальном catalog.json).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};

use crate::json::null_default;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ResourceType {
    Plugin,
    Script,
    Program,
    Preset,
    Overlay,
    Sound,
    Texture,
    Template,
    Extension,
    #[default]
    Other,
}

impl ResourceType {
    pub fn parse(s: &str) -> Option<ResourceType> {
        Some(match s.trim().to_lowercase().as_str() {
            "plugin" => ResourceType::Plugin,
            "script" => ResourceType::Script,
            "program" => ResourceType::Program,
            "preset" => ResourceType::Preset,
            "overlay" => ResourceType::Overlay,
            "sound" => ResourceType::Sound,
            "texture" => ResourceType::Texture,
            "template" => ResourceType::Template,
            "extension" => ResourceType::Extension,
            "other" => ResourceType::Other,
            _ => return None,
        })
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            ResourceType::Plugin => "Plugin",
            ResourceType::Script => "Script",
            ResourceType::Program => "Program",
            ResourceType::Preset => "Preset",
            ResourceType::Overlay => "Overlay",
            ResourceType::Sound => "Sound",
            ResourceType::Texture => "Texture",
            ResourceType::Template => "Template",
            ResourceType::Extension => "Extension",
            ResourceType::Other => "Other",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum InstallationType {
    #[default]
    Manual,
    CopyToFolder,
    Installer,
    Script,
    Extension,
}

fn de_type<'de, D: Deserializer<'de>>(d: D) -> Result<ResourceType, D::Error> {
    let s: Option<String> = Option::deserialize(d)?;
    Ok(s.as_deref().and_then(ResourceType::parse).unwrap_or_default())
}

fn de_kind<'de, D: Deserializer<'de>>(d: D) -> Result<Option<ResourceType>, D::Error> {
    let s: Option<String> = Option::deserialize(d)?;
    Ok(s.as_deref().and_then(ResourceType::parse))
}

fn de_install<'de, D: Deserializer<'de>>(d: D) -> Result<InstallationType, D::Error> {
    let s: Option<String> = Option::deserialize(d)?;
    Ok(match s.unwrap_or_default().trim().to_lowercase().as_str() {
        "copytofolder" => InstallationType::CopyToFolder,
        "installer" => InstallationType::Installer,
        "script" => InstallationType::Script,
        "extension" => InstallationType::Extension,
        _ => InstallationType::Manual,
    })
}

fn de_date<'de, D: Deserializer<'de>>(d: D) -> Result<DateTime<Utc>, D::Error> {
    let s: Option<String> = Option::deserialize(d)?;
    Ok(s.as_deref().and_then(parse_date).unwrap_or(DateTime::<Utc>::MIN_UTC))
}

pub fn parse_date(s: &str) -> Option<DateTime<Utc>> {
    let s = s.trim();
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Some(t.with_timezone(&Utc));
    }
    chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f").ok().map(|n| n.and_utc())
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ResourceLink {
    #[serde(deserialize_with = "null_default")]
    pub label: String,
    #[serde(deserialize_with = "null_default")]
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label_en: Option<String>,
}

impl ResourceLink {
    /// Подпись на языке интерфейса.
    pub fn shown_label(&self) -> &str {
        self.label_in(crate::lang::english())
    }

    pub fn label_in(&self, english: bool) -> &str {
        self.label_en.as_deref().filter(|l| english && !l.trim().is_empty()).unwrap_or(&self.label)
    }
}

/// Тексты карточки на выбранном языке.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShownTexts<'a> {
    pub description: &'a str,
    pub long_description: Option<&'a str>,
    pub category: &'a str,
    pub author: Option<&'a str>,
    pub tags: &'a [String],
}

/// Тексты карточки на английском. Пустое поле — перевода нет, показывается основное.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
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
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct InstallDetection {
    pub exe_path: Option<String>,
    pub uninstall_name: Option<String>,
    pub registry_key: Option<String>,
    pub registry_value: Option<String>,
    pub min_version: Option<String>,
    /// Версия должна быть ниже этой: 2020 (17.x) не спутается с 2024 (24.x).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_version: Option<String>,
    /// Все эти файлы должны быть на месте (плагин или скрипт в папке редактора).
    #[serde(deserialize_with = "null_default", skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Имя в «Установленных приложениях» должно встретиться целиком (автопризнак по названию).
    #[serde(skip)]
    pub whole_name: bool,
}

impl InstallDetection {
    pub fn has_rules(&self) -> bool {
        [&self.exe_path, &self.uninstall_name, &self.registry_key].iter().any(|v| v.as_deref().is_some_and(|s| !s.trim().is_empty()))
            || self.files.iter().any(|f| !f.trim().is_empty())
    }
}

/// Сведения о сборке для пользователя: тип, автор, архитектура, опасные файлы.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct PackageBuild {
    pub kind: eh_shared::build_info::BuildKind,
    pub author: Option<String>,
    pub arch: Option<String>,
    #[serde(deserialize_with = "null_default")]
    pub findings: Vec<eh_shared::build_info::Finding>,
}

impl PackageBuild {
    pub fn info(&self) -> eh_shared::build_info::BuildInfo {
        eh_shared::build_info::BuildInfo {
            kind: self.kind,
            author: self.author.clone(),
            arch: self.arch.clone(),
            findings: self.findings.clone(),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct PackageFileInfo {
    #[serde(deserialize_with = "null_default")]
    pub name: String,
    pub size_bytes: i64,
    #[serde(deserialize_with = "null_default")]
    pub url: String,
    /// SHA-256, проверенный сервером полной загрузкой: скачанный файл должен совпасть.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ResourcePackage {
    #[serde(deserialize_with = "null_default")]
    pub id: String,
    pub version: Option<String>,
    pub mode: String,
    pub installer_path: Option<String>,
    #[serde(deserialize_with = "null_default")]
    pub detection: InstallDetection,
    #[serde(deserialize_with = "null_default")]
    pub files: Vec<PackageFileInfo>,
    /// installer, portable, copy, manual; None — установщик (старые серверы).
    pub method: Option<String>,
    pub portable_exe: Option<String>,
    /// Параметры командной строки установщика (задаёт владелец карточки).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installer_args: Option<String>,
    #[serde(deserialize_with = "crate::json::lenient", skip_serializing_if = "Option::is_none")]
    pub target: Option<eh_shared::install_recipe::PluginTarget>,
    #[serde(deserialize_with = "crate::json::lenient", skip_serializing_if = "Option::is_none")]
    pub build: Option<PackageBuild>,
    /// Нужная программа этой версии: не указана — как у карточки, «none» — не нужна,
    /// иначе — название редактора («Photoshop» у Sapphire PS).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

impl Default for ResourcePackage {
    fn default() -> Self {
        ResourcePackage {
            id: String::new(),
            version: None,
            mode: "auto".into(),
            installer_path: None,
            detection: InstallDetection::default(),
            files: vec![],
            method: None,
            portable_exe: None,
            installer_args: None,
            target: None,
            build: None,
            host: None,
        }
    }
}

impl ResourcePackage {
    pub fn install_method(&self) -> eh_shared::install_recipe::InstallMethod {
        self.method.as_deref().and_then(eh_shared::install_recipe::InstallMethod::parse).unwrap_or_default()
    }

    /// «2024 — RePack by X»: подпись версии с типом сборки (если он известен).
    pub fn build_label(&self, version: &str) -> String {
        match &self.build {
            Some(b) => b.info().version_label(version),
            None => version.to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Resource {
    #[serde(deserialize_with = "null_default")]
    pub id: String,
    #[serde(deserialize_with = "null_default")]
    pub slug: String,
    #[serde(deserialize_with = "null_default")]
    pub title: String,
    #[serde(deserialize_with = "null_default")]
    pub description: String,
    pub long_description: Option<String>,
    /// Совместимый тип (Program у старых серверов приходит как Other).
    #[serde(rename = "type", deserialize_with = "de_type")]
    pub compat_type: ResourceType,
    /// Настоящий тип; если знаком — главнее `type`.
    #[serde(deserialize_with = "de_kind")]
    pub kind: Option<ResourceType>,
    #[serde(deserialize_with = "null_default")]
    pub application: String,
    #[serde(deserialize_with = "null_default")]
    pub category: String,
    pub thumbnail: Option<String>,
    pub version: String,
    pub author: Option<String>,
    #[serde(deserialize_with = "null_default")]
    pub tags: Vec<String>,
    /// Английские тексты; у старого сервера и в старом кэше их нет.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub en: Option<ResourceTexts>,
    pub file_name: Option<String>,
    pub file_size: i64,
    pub download_url: Option<String>,
    pub documentation_url: Option<String>,
    #[serde(deserialize_with = "null_default")]
    pub links: Vec<ResourceLink>,
    #[serde(deserialize_with = "de_install")]
    pub installation_type: InstallationType,
    #[serde(deserialize_with = "null_default")]
    pub supported_versions: Vec<String>,
    #[serde(deserialize_with = "de_date")]
    pub published_at: DateTime<Utc>,
    #[serde(deserialize_with = "de_date")]
    pub updated_at: DateTime<Utc>,
    pub is_featured: bool,
    pub is_free: bool,
    pub owner_only: bool,
    pub checksum: Option<String>,
    pub package: Option<ResourcePackage>,
    #[serde(deserialize_with = "null_default")]
    pub packages: Vec<ResourcePackage>,
    /// Для версии: id карточки, из которой она взята.
    #[serde(skip)]
    pub version_of: Option<String>,
}

impl Default for Resource {
    fn default() -> Self {
        Resource {
            id: String::new(),
            slug: String::new(),
            title: String::new(),
            description: String::new(),
            long_description: None,
            compat_type: ResourceType::Other,
            kind: None,
            application: String::new(),
            category: String::new(),
            thumbnail: None,
            version: "1.0.0".into(),
            author: None,
            tags: vec![],
            en: None,
            file_name: None,
            file_size: 0,
            download_url: None,
            documentation_url: None,
            links: vec![],
            installation_type: InstallationType::Manual,
            supported_versions: vec![],
            published_at: DateTime::<Utc>::MIN_UTC,
            updated_at: DateTime::<Utc>::MIN_UTC,
            is_featured: false,
            is_free: true,
            owner_only: false,
            checksum: None,
            package: None,
            packages: vec![],
            version_of: None,
        }
    }
}

fn cyrillic(s: &str) -> bool {
    s.chars().any(|c| matches!(c, '\u{0400}'..='\u{04FF}'))
}

impl Resource {
    pub fn resource_type(&self) -> ResourceType {
        self.kind.unwrap_or(self.compat_type)
    }

    /// Тексты карточки на языке интерфейса; перевода нет — основное поле.
    pub fn shown(&self) -> ShownTexts<'_> {
        self.texts_in(crate::lang::english())
    }

    pub fn texts_in(&self, english: bool) -> ShownTexts<'_> {
        let en = self.en.as_ref().filter(|_| english);
        let filled = |s: &&str| !s.trim().is_empty();
        ShownTexts {
            description: en.map(|e| e.description.as_str()).filter(filled).unwrap_or(&self.description),
            long_description: en.and_then(|e| e.long_description.as_deref()).filter(filled).or(self.long_description.as_deref()),
            category: en.map(|e| e.category.as_str()).filter(filled).unwrap_or(&self.category),
            author: en.and_then(|e| e.author.as_deref()).filter(filled).or(self.author.as_deref()),
            tags: en.map(|e| e.tags.as_slice()).filter(|t| !t.is_empty()).unwrap_or(&self.tags),
        }
    }

    /// Поля, которые в английском интерфейсе остались бы русскими.
    pub fn untranslated(&self) -> Vec<&'static str> {
        let empty = ResourceTexts::default();
        let en = self.en.as_ref().unwrap_or(&empty);
        let mut out = vec![];
        if cyrillic(&self.description) && en.description.trim().is_empty() {
            out.push("description");
        }
        if self.long_description.as_deref().is_some_and(cyrillic) && en.long_description.as_deref().unwrap_or("").trim().is_empty() {
            out.push("longDescription");
        }
        if cyrillic(&self.category) && en.category.trim().is_empty() {
            out.push("category");
        }
        if self.author.as_deref().is_some_and(cyrillic) && en.author.as_deref().unwrap_or("").trim().is_empty() {
            out.push("author");
        }
        if self.tags.iter().any(|t| cyrillic(t)) && en.tags.is_empty() {
            out.push("tags");
        }
        if self.links.iter().any(|l| cyrillic(&l.label) && l.label_en.as_deref().unwrap_or("").trim().is_empty()) {
            out.push("links");
        }
        let texts = [en.description.as_str(), en.long_description.as_deref().unwrap_or(""), en.category.as_str(), en.author.as_deref().unwrap_or("")];
        if texts.iter().any(|t| cyrillic(t)) || en.tags.iter().any(|t| cyrillic(t)) || self.links.iter().any(|l| l.label_en.as_deref().is_some_and(cyrillic)) {
            out.push("en");
        }
        out
    }

    /// Версии для установки: список с сервера или единственный основной пакет.
    pub fn install_packages(&self) -> Vec<ResourcePackage> {
        if !self.packages.is_empty() {
            return self.packages.clone();
        }
        match &self.package {
            Some(p) if !p.files.is_empty() => vec![p.clone()],
            _ => vec![],
        }
    }

    /// Id карточки в каталоге (у версии — исходной карточки).
    pub fn card_id(&self) -> &str {
        self.version_of.as_deref().unwrap_or(&self.id)
    }

    /// Карточка с выбранной версией вместо основной. Основная версия сохраняет Id
    /// карточки (прежние задачи и докачка продолжают работать), остальные получают свой.
    pub fn for_package(&self, package: &ResourcePackage) -> Resource {
        let packages = self.install_packages();
        let primary = packages.is_empty() || packages[0] == *package || (!package.id.is_empty() && packages[0].id == package.id);
        let mut variant = self.clone();
        variant.package = Some(package.clone());
        variant.version_of = Some(self.card_id().to_string());
        if !primary {
            variant.id = format!("{}@{}", self.card_id(), package.id);
        }
        if (!primary || packages.len() > 1) && package.version.as_deref().is_some_and(|v| !v.trim().is_empty()) {
            let token = crate::card_versions::version_token(&self.title, Some(&self.version));
            variant.title = crate::card_versions::title_for(&self.title, token.as_deref(), package.version.as_deref().unwrap_or(""));
        }
        variant
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct CatalogResponse {
    pub version: String,
    #[serde(deserialize_with = "null_default")]
    pub resources: Vec<Resource>,
}
