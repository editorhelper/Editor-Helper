//! Первый запуск: в совсем чистое хранилище кладётся демонстрационный каталог.
//! Повторно демо не возвращается: файл каталога или метка `.seeded` означают, что
//! хранилище уже живёт своей жизнью (удалил все карточки — они не воскреснут).

use std::path::Path;

use serde::Deserialize;

use super::model::{FileSourceRef, ResourceRecord};
use super::repository::CatalogRepository;
use crate::json_ci::{self, null_default};
use crate::time::NetDate;

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct LegacyCatalog {
    #[serde(deserialize_with = "null_default")]
    resources: Vec<LegacyResource>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct LegacyResource {
    id: String,
    slug: String,
    title: String,
    description: String,
    long_description: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    application: String,
    category: String,
    thumbnail: Option<String>,
    version: String,
    author: Option<String>,
    #[serde(deserialize_with = "null_default")]
    tags: Vec<String>,
    file_name: Option<String>,
    file_size: i64,
    download_url: Option<String>,
    installation_type: String,
    #[serde(deserialize_with = "null_default")]
    supported_versions: Vec<String>,
    published_at: NetDate,
    updated_at: NetDate,
    is_featured: bool,
    is_free: bool,
    checksum: Option<String>,
}

impl Default for LegacyResource {
    fn default() -> Self {
        LegacyResource {
            id: String::new(),
            slug: String::new(),
            title: String::new(),
            description: String::new(),
            long_description: None,
            kind: "Other".into(),
            application: String::new(),
            category: String::new(),
            thumbnail: None,
            version: "1.0.0".into(),
            author: None,
            tags: vec![],
            file_name: None,
            file_size: 0,
            download_url: None,
            installation_type: "Manual".into(),
            supported_versions: vec![],
            published_at: NetDate::min(),
            updated_at: NetDate::min(),
            is_featured: false,
            is_free: true,
            checksum: None,
        }
    }
}

impl LegacyResource {
    fn into_record(self) -> ResourceRecord {
        let sha = self.checksum.as_deref().and_then(|c| c.strip_prefix("sha256:")).map(str::to_string);
        ResourceRecord {
            id: self.id,
            slug: self.slug,
            title: self.title,
            description: self.description,
            long_description: self.long_description,
            kind: self.kind,
            application: self.application,
            category: self.category,
            version: self.version,
            author: self.author,
            tags: self.tags,
            supported_versions: self.supported_versions,
            file_name: self.file_name.clone(),
            file_size: self.file_size,
            installation_type: self.installation_type,
            published_at: self.published_at,
            updated_at: self.updated_at,
            is_featured: self.is_featured,
            is_free: self.is_free,
            checksum: self.checksum,
            status: "published".into(),
            source: FileSourceRef {
                kind: "local".into(),
                local_path: self.download_url,
                file_name: self.file_name,
                size_bytes: self.file_size,
                sha256: sha,
                ..Default::default()
            },
            banner: self.thumbnail.filter(|t| !t.trim().is_empty()).map(|t| FileSourceRef {
                kind: "local".into(),
                file_name: Path::new(&t).file_name().map(|n| n.to_string_lossy().into_owned()),
                local_path: Some(t),
                ..Default::default()
            }),
            ..Default::default()
        }
    }
}

pub async fn seed(repository: &CatalogRepository, seed_root: &Path) -> anyhow::Result<()> {
    let data_dir = repository.data_dir();
    let marker = data_dir.join(".seeded");
    if marker.exists() || data_dir.join("catalog.json").exists() {
        return Ok(());
    }
    if !repository.load_catalog().await?.resources.is_empty() {
        return Ok(());
    }
    let catalog_path = seed_root.join("Catalog").join("catalog.json");
    let Ok(text) = std::fs::read_to_string(&catalog_path) else { return Ok(()) };
    // Старый каталог повреждён — стартуем пустыми, это не смертельно
    let Ok(legacy) = json_ci::from_str_ci::<LegacyCatalog>(text.trim_start_matches('\u{feff}')) else { return Ok(()) };
    if legacy.resources.is_empty() {
        return Ok(());
    }
    let files_root = data_dir.join("files");
    for item in legacy.resources {
        copy_if_exists(seed_root, &files_root, item.download_url.as_deref());
        copy_if_exists(seed_root, &files_root, item.thumbnail.as_deref());
        repository.upsert(item.into_record()).await?;
    }
    std::fs::create_dir_all(data_dir)?;
    std::fs::write(&marker, crate::time::now_o())?;
    Ok(())
}

fn copy_if_exists(seed_root: &Path, files_root: &Path, relative: Option<&str>) {
    let Some(relative) = relative.filter(|r| !r.trim().is_empty() && !r.starts_with("http")) else { return };
    // Относительный путь из демо-каталога: без выхода за пределы папок
    let Some(safe) = eh_shared::package_plan::normalize_relative_path(Some(relative)) else { return };
    let source = seed_root.join(&safe);
    if !source.is_file() {
        return;
    }
    let target = files_root.join(&safe);
    if let Some(dir) = target.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if !target.exists() {
        let _ = std::fs::copy(source, target);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn seeds_once_into_empty_storage() {
        let seed_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(seed_dir.path().join("Catalog")).unwrap();
        std::fs::write(seed_dir.path().join("Catalog/catalog.json"), include_str!("../../tests/data/seed-catalog.json")).unwrap();
        std::fs::create_dir_all(seed_dir.path().join("Data/Assets")).unwrap();
        std::fs::write(seed_dir.path().join("Data/Assets/motion-tools.zxp"), b"zxp").unwrap();

        let data = tempfile::tempdir().unwrap();
        let repo = CatalogRepository::new(data.path()).unwrap();
        seed(&repo, seed_dir.path()).await.unwrap();
        let catalog = repo.load_catalog().await.unwrap();
        assert!(!catalog.resources.is_empty());
        let motion = catalog.resources.iter().find(|r| r.id == "ae-motion-tools-v2").unwrap();
        assert_eq!(motion.status, "published");
        assert_eq!(motion.source.sha256.as_deref().map(|s| s.len()), Some(64));
        assert!(data.path().join("files/Data/Assets/motion-tools.zxp").exists());
        assert!(data.path().join(".seeded").exists());

        // Удалили всё — демо не возвращается
        repo.update_catalog(|c| c.resources.clear()).await.unwrap();
        seed(&repo, seed_dir.path()).await.unwrap();
        assert!(repo.load_catalog().await.unwrap().resources.is_empty());
    }
}
