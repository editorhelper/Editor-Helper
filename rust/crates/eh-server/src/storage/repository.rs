//! Каталог на диске: карточки (`catalog.json`) и обнаруженные в канале документы
//! (`discovered.json`). Удалённые карточки попадают в корзину (`trash/`, последние 200).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::model::*;
use super::store::{JsonFileStore, StoreError};
use crate::json_ci;
use crate::time::NetDate;

pub struct CatalogRepository {
    data_dir: PathBuf,
    catalog: JsonFileStore<CatalogData>,
    discovered: JsonFileStore<DiscoveredData>,
}

/// Короткий постоянный идентификатор пакета: 8 hex-символов, как `Guid.ToString("N")[..8]`.
pub fn new_package_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..8].to_string()
}

impl CatalogRepository {
    pub fn new(data_dir: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(data_dir)?;
        Ok(CatalogRepository {
            data_dir: data_dir.to_path_buf(),
            catalog: JsonFileStore::new(data_dir.join("catalog.json")),
            discovered: JsonFileStore::new(data_dir.join("discovered.json")),
        })
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub async fn load_catalog(&self) -> Result<CatalogData, StoreError> {
        self.catalog.load().await
    }

    /// Любая запись каталога заодно дополняет английские тексты карточек.
    pub async fn update_catalog<R>(&self, change: impl FnOnce(&mut CatalogData) -> R) -> Result<R, StoreError> {
        self.catalog
            .update(|catalog| {
                let result = change(catalog);
                localize(catalog);
                result
            })
            .await
    }

    pub async fn load_discovered(&self) -> Result<DiscoveredData, StoreError> {
        self.discovered.load().await
    }

    pub async fn update_discovered<R>(&self, change: impl FnOnce(&mut DiscoveredData) -> R) -> Result<R, StoreError> {
        self.discovered.update(change).await
    }

    /// Карточка по id или slug без учёта регистра.
    pub async fn find(&self, id_or_slug: &str) -> Result<Option<ResourceRecord>, StoreError> {
        let catalog = self.catalog.load().await?;
        let key = id_or_slug.to_lowercase();
        Ok(catalog.resources.into_iter().find(|r| r.id.to_lowercase() == key || r.slug.to_lowercase() == key))
    }

    pub async fn upsert(&self, mut record: ResourceRecord) -> Result<ResourceRecord, StoreError> {
        self.catalog
            .update(move |catalog| {
                record.updated_at = NetDate::now();
                crate::l10n::fill(&mut record);
                match catalog.resources.iter().position(|r| r.id == record.id) {
                    Some(i) => catalog.resources[i] = record.clone(),
                    None => catalog.resources.push(record.clone()),
                }
                catalog.last_updated = NetDate::now();
                record
            })
            .await
    }

    pub async fn delete(&self, id: &str) -> Result<bool, StoreError> {
        let trash = self.trash_dir();
        self.catalog
            .update(|catalog| {
                let Some(victim) = catalog.resources.iter().find(|r| r.id == id).cloned() else {
                    return false;
                };
                // Сначала копия, потом удаление: ошибочное удаление можно откатить
                save_to_trash(&trash, &victim);
                catalog.resources.retain(|r| r.id != id);
                catalog.last_updated = NetDate::now();
                true
            })
            .await
    }

    pub fn trash_dir(&self) -> PathBuf {
        self.data_dir.join("trash")
    }

    /// Карточки в корзине: имя файла и карточка, новые сверху.
    pub fn list_trash(&self) -> Vec<(String, ResourceRecord)> {
        let mut names: Vec<PathBuf> = match std::fs::read_dir(self.trash_dir()) {
            Ok(rd) => rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|e| e == "json")).collect(),
            Err(_) => return vec![],
        };
        names.sort();
        names.reverse();
        names
            .into_iter()
            .filter_map(|p| {
                let text = std::fs::read_to_string(&p).ok()?;
                let record: ResourceRecord = json_ci::from_str_ci(text.trim_start_matches('\u{feff}')).ok()?;
                Some((p.file_name()?.to_string_lossy().into_owned(), record))
            })
            .collect()
    }

    /// Возвращает карточку из корзины. Имя берётся только из списка корзины, путей нет.
    pub async fn restore_from_trash(&self, name: &str) -> Result<Option<ResourceRecord>, StoreError> {
        let Some((file, record)) = self.list_trash().into_iter().find(|(n, _)| n == name) else {
            return Ok(None);
        };
        let restored = self.upsert(record).await?;
        let _ = std::fs::remove_file(self.trash_dir().join(file));
        Ok(Some(restored))
    }

    /// Старые файлы каталога могли не содержать статус: такие карточки опубликованы.
    pub async fn migrate(&self) -> Result<(), StoreError> {
        self.catalog
            .update(|catalog| {
                for r in &mut catalog.resources {
                    if r.status.is_empty() {
                        r.status = "published".into();
                    }
                }
            })
            .await
    }

    /// Карточки без английских текстов получают их из памяти переводов. Каталог, в
    /// котором дополнять нечего, не переписывается.
    pub async fn localize(&self) -> Result<usize, StoreError> {
        let catalog = self.catalog.load().await?;
        if !catalog.resources.iter().any(|r| crate::l10n::fill(&mut r.clone())) {
            return Ok(0);
        }
        self.catalog
            .update(|catalog| {
                let changed = localize(catalog);
                if changed > 0 {
                    // клиенты перечитывают каталог по этой отметке
                    catalog.last_updated = NetDate::now();
                }
                changed
            })
            .await
    }

    /// Пакеты без постоянного Id получают его. Повторный запуск ничего не меняет.
    pub async fn ensure_package_ids(&self) -> Result<(), StoreError> {
        let catalog = self.catalog.load().await?;
        let needs = catalog.resources.iter().any(|r| {
            let mut ids = HashSet::new();
            r.all_packages().iter().any(|p| p.id.trim().is_empty() || !ids.insert(p.id.to_lowercase()))
        });
        if !needs {
            return Ok(());
        }
        self.catalog
            .update(|catalog| {
                for r in &mut catalog.resources {
                    ensure_ids(r);
                }
            })
            .await
    }
}

fn localize(catalog: &mut CatalogData) -> usize {
    catalog.resources.iter_mut().map(|r| crate::l10n::fill(r) as usize).sum()
}

/// Уникальные Id пакетов карточки: пустые и повторяющиеся получают новый.
pub fn ensure_ids(record: &mut ResourceRecord) {
    let mut used = HashSet::new();
    for p in record.all_packages_mut() {
        if p.id.trim().is_empty() || !used.insert(p.id.to_lowercase()) {
            loop {
                p.id = new_package_id();
                if used.insert(p.id.to_lowercase()) {
                    break;
                }
            }
        }
    }
}

fn save_to_trash(trash: &Path, record: &ResourceRecord) {
    // Корзина не должна мешать удалению: ошибки только глотаются
    let _ = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(trash)?;
        let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%3f");
        let suffix = &uuid::Uuid::new_v4().simple().to_string()[..6];
        let json = json_ci::to_storage_string(record).map_err(std::io::Error::other)?;
        std::fs::write(trash.join(format!("{stamp}-{suffix}.json")), json)?;
        let mut files: Vec<PathBuf> =
            std::fs::read_dir(trash)?.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|e| e == "json")).collect();
        files.sort();
        files.reverse();
        for old in files.into_iter().skip(200) {
            let _ = std::fs::remove_file(old);
        }
        Ok(())
    })();
}
