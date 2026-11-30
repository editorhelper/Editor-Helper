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

    pub async fn update_catalog<R>(&self, change: impl FnOnce(&mut CatalogData) -> R) -> Result<R, StoreError> {
        self.catalog.update(change).await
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Настоящий файл каталога C#-сервера читается и записывается без потерь.
    #[tokio::test]
    async fn reads_csharp_catalog_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let sample = include_str!("../../tests/data/catalog-csharp.json");
        std::fs::write(dir.path().join("catalog.json"), sample).unwrap();
        let repo = CatalogRepository::new(dir.path()).unwrap();
        let before = repo.load_catalog().await.unwrap();
        assert!(!before.resources.is_empty());
        let first = &before.resources[0];
        assert_eq!(first.id, "ae-motion-tools-v2");
        assert_eq!(first.kind, "Plugin");
        assert_eq!(first.source.local_path.as_deref(), Some("Data/Assets/motion-tools.zxp"));
        assert!(first.is_featured && !first.is_free);

        // Запись и повторное чтение дают те же данные
        repo.update_catalog(|_| ()).await.unwrap();
        let after = repo.load_catalog().await.unwrap();
        assert_eq!(before, after);
        assert!(dir.path().join("catalog.json.bak").exists());
        let text = std::fs::read_to_string(dir.path().join("catalog.json")).unwrap();
        assert!(text.contains("\"Resources\"") && text.contains("\"PublishedAt\""), "PascalCase как у C#");
    }

    #[tokio::test]
    async fn corrupt_file_is_set_aside_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("catalog.json"), "{ broken").unwrap();
        let repo = CatalogRepository::new(dir.path()).unwrap();
        let err = repo.load_catalog().await.unwrap_err();
        assert!(err.to_string().contains("повреждён"));
        let aside = std::fs::read_dir(dir.path()).unwrap().filter_map(|e| e.ok()).any(|e| e.file_name().to_string_lossy().contains(".corrupt-"));
        assert!(aside);
    }

    #[tokio::test]
    async fn delete_goes_to_trash_and_restores() {
        let dir = tempfile::tempdir().unwrap();
        let repo = CatalogRepository::new(dir.path()).unwrap();
        let record = ResourceRecord { id: "x1".into(), slug: "x".into(), title: "X".into(), ..Default::default() };
        repo.upsert(record).await.unwrap();
        assert!(repo.delete("x1").await.unwrap());
        assert!(!repo.delete("x1").await.unwrap());
        let trash = repo.list_trash();
        assert_eq!(trash.len(), 1);
        assert_eq!(trash[0].1.title, "X");
        let restored = repo.restore_from_trash(&trash[0].0).await.unwrap().unwrap();
        assert_eq!(restored.id, "x1");
        assert!(repo.find("X").await.unwrap().is_some(), "поиск по slug без регистра");
        assert!(repo.list_trash().is_empty());
        assert!(repo.restore_from_trash("../catalog.json").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn package_ids_are_assigned_once() {
        let dir = tempfile::tempdir().unwrap();
        let repo = CatalogRepository::new(dir.path()).unwrap();
        let mut record = ResourceRecord { id: "p".into(), ..Default::default() };
        record.package = Some(InstallPackage::default());
        record.extra_packages = vec![InstallPackage { id: "dup".into(), ..Default::default() }, InstallPackage { id: "DUP".into(), ..Default::default() }];
        repo.update_catalog(|c| c.resources.push(record)).await.unwrap();
        repo.ensure_package_ids().await.unwrap();
        let first = repo.find("p").await.unwrap().unwrap();
        let ids: Vec<String> = first.all_packages().iter().map(|p| p.id.clone()).collect();
        assert_eq!(ids.len(), 3);
        assert!(ids.iter().all(|i| i.len() == 8 || i == "dup"));
        let unique: HashSet<String> = ids.iter().map(|i| i.to_lowercase()).collect();
        assert_eq!(unique.len(), 3);
        repo.ensure_package_ids().await.unwrap();
        let again: Vec<String> = repo.find("p").await.unwrap().unwrap().all_packages().iter().map(|p| p.id.clone()).collect();
        assert_eq!(ids, again);
    }
}
