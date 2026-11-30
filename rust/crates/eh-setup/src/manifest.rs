//! Список установленных файлов `uninstall\install-manifest.json` (формат C#
//! `InstallManifest.cs`: PascalCase). По нему обновление убирает файлы прошлой версии,
//! а деинсталлятор удаляет ровно своё. Манифест C#-установки читается как есть.

use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::path_safe;

pub const FILE_NAME: &str = "install-manifest.json";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "PascalCase")]
pub struct ManifestFile {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub sha256: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Manifest {
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub files: Vec<ManifestFile>,
}

pub fn path_for(install_folder: &Path) -> PathBuf {
    install_folder.join("uninstall").join(FILE_NAME)
}

impl Manifest {
    /// None — манифеста нет или он нечитаем. Путям из файла на диске пользователя не
    /// доверяем: опасные отбрасываются.
    pub fn load(install_folder: &Path) -> Option<Manifest> {
        let text = std::fs::read_to_string(path_for(install_folder)).ok()?;
        let mut m: Manifest = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
        m.files.retain(|f| path_safe::is_safe_relative(&f.path));
        Some(m)
    }

    pub fn save(&self, install_folder: &Path) -> std::io::Result<()> {
        let path = path_for(install_folder);
        std::fs::create_dir_all(path.parent().unwrap())?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self).map_err(std::io::Error::other)?)?;
        std::fs::rename(&tmp, &path)
    }

    /// Манифест по файлам папки: размер и SHA-256 (строчные hex, как в C#).
    pub fn build(folder: &Path, version: &str) -> std::io::Result<Manifest> {
        let mut files = vec![];
        walk(folder, folder, &mut files)?;
        files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(Manifest { version: version.to_string(), files })
    }
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<ManifestFile>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            walk(root, &path, out)?;
        } else {
            let rel = path_safe::normalize(&path.strip_prefix(root).map_err(std::io::Error::other)?.to_string_lossy());
            let (size, sha256) = hash_file(&path)?;
            out.push(ManifestFile { path: rel, size, sha256 });
        }
    }
    Ok(())
}

pub fn hash_file(path: &Path) -> std::io::Result<(u64, String)> {
    let mut f = std::io::BufReader::new(std::fs::File::open(path)?);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut size = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    Ok((size, hex::encode(hasher.finalize())))
}
