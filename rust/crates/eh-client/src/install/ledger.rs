//! Журнал установленного через Editor Helper (`installed-apps.json`): что именно поставлено
//! для версии ресурса — каждый скопированный файл, папки, которые создал сам Editor Helper,
//! и запись «Установленных приложений» для программ с установщиком. Удаление снимает
//! только записанное здесь: чужие файлы рядом (другие плагины, проекты пользователя)
//! не трогаются, а папка удаляется, только если её создал Editor Helper и она опустела.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct InstalledRecord {
    /// copy (плагин, скрипт), portable, installer
    pub method: String,
    /// Скопированные файлы (полные пути)
    pub files: Vec<PathBuf>,
    /// Папки, которых не было до установки (удаляются, только если пусты)
    pub dirs: Vec<PathBuf>,
    /// Куда ставили: папка редактора или папка portable-программы
    pub root: Option<PathBuf>,
    /// Писали с правами администратора — и удалять понадобится так же
    pub elevated: bool,
    /// Запись «Установленных приложений» (у программ с установщиком)
    pub uninstall_name: Option<String>,
    pub version: Option<String>,
    pub installed_at: i64,
}

pub struct Ledger {
    file: PathBuf,
    cache: Mutex<Option<BTreeMap<String, InstalledRecord>>>,
}

impl Ledger {
    pub fn new(file: PathBuf) -> Ledger {
        Ledger { file, cache: Mutex::new(None) }
    }

    fn load(&self) -> BTreeMap<String, InstalledRecord> {
        let mut slot = self.cache.lock().unwrap();
        if let Some(m) = slot.as_ref() {
            return m.clone();
        }
        let map: BTreeMap<String, InstalledRecord> = std::fs::read_to_string(&self.file)
            .ok()
            .and_then(|t| serde_json::from_str(t.trim_start_matches('\u{feff}')).ok())
            .unwrap_or_default();
        *slot = Some(map.clone());
        map
    }

    fn save(&self, map: BTreeMap<String, InstalledRecord>) {
        if let Ok(text) = serde_json::to_string_pretty(&map) {
            let _ = crate::safe_file::write_atomic(&self.file, &text);
        }
        *self.cache.lock().unwrap() = Some(map);
    }

    pub fn get(&self, variant_id: &str) -> Option<InstalledRecord> {
        self.load().into_iter().find(|(k, _)| k.eq_ignore_ascii_case(variant_id)).map(|(_, v)| v)
    }

    pub fn put(&self, variant_id: &str, record: InstalledRecord) {
        let mut map = self.load();
        map.retain(|k, _| !k.eq_ignore_ascii_case(variant_id));
        map.insert(variant_id.to_string(), record);
        self.save(map);
    }

    /// Все записи (версия карточки → что поставлено).
    pub fn all(&self) -> Vec<(String, InstalledRecord)> {
        self.load().into_iter().collect()
    }

    pub fn remove(&self, variant_id: &str) {
        let mut map = self.load();
        let before = map.len();
        map.retain(|k, _| !k.eq_ignore_ascii_case(variant_id));
        if map.len() != before {
            self.save(map);
        }
    }
}

/// Доступное обновление установленной версии.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageUpdate {
    /// Карточка каталога (её открывает уведомление)
    pub card_id: String,
    /// Установленная версия карточки (ключ журнала)
    pub variant_id: String,
    pub title: String,
    pub installed: String,
    pub available: String,
}

/// Обновления установленного через Editor Helper: та же версия карточки (тот же пакет), а
/// в каталоге её номер новее записанного при установке. Другие версии программы (2020 и
/// 2024 — разные пакеты) обновлением не считаются, номера, которые нельзя сравнить
/// («RePack»), — тоже: уведомлять можно только о том, что точно подходит.
pub fn available_updates(resources: &[crate::model::Resource], ledger: &Ledger) -> Vec<PackageUpdate> {
    let records = ledger.load();
    let mut out = vec![];
    for card in resources {
        for package in card.install_packages() {
            let variant = card.for_package(&package);
            let Some(record) = records.iter().find(|(k, _)| k.eq_ignore_ascii_case(&variant.id)).map(|(_, r)| r) else { continue };
            let (Some(installed), Some(available)) = (record.version.as_deref().map(str::trim), package.version.as_deref().map(str::trim)) else { continue };
            if eh_shared::SemVer::is_newer(available, installed) {
                out.push(PackageUpdate {
                    card_id: card.id.clone(),
                    variant_id: variant.id.clone(),
                    title: card.title.clone(),
                    installed: installed.to_string(),
                    available: available.to_string(),
                });
            }
        }
    }
    out
}

/// Папки, которых ещё нет на пути от `root` к каждому файлу: их создаст копирование.
/// Самые глубокие — первыми (в таком порядке их и удалять). Сам `root` не входит, если существует.
pub fn missing_dirs(root: &Path, files: &[PathBuf]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = vec![];
    for f in files {
        let mut dir = f.parent().map(Path::to_path_buf);
        while let Some(d) = dir {
            if !d.starts_with(root) || d.exists() {
                break;
            }
            if !out.contains(&d) {
                out.push(d.clone());
            }
            if d == root {
                break;
            }
            dir = d.parent().map(Path::to_path_buf);
        }
    }
    out.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    out
}
