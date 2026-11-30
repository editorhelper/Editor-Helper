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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_csharp_manifest_and_drops_unsafe_paths() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("uninstall")).unwrap();
        // Так пишет C# (System.Text.Json, WriteIndented, с BOM от File.WriteAllText нет)
        let cs = r#"{
  "Version": "0.0.2-beta",
  "Files": [
    { "Path": "EditorHelper.dll", "Size": 12, "Sha256": "ab" },
    { "Path": "../../Windows/evil.dll", "Size": 1, "Sha256": "cd" },
    { "Path": "runtimes/win-x64/native/e_sqlite3.dll", "Size": 5, "Sha256": "ef" }
  ]
}"#;
        std::fs::write(path_for(dir.path()), cs).unwrap();
        let m = Manifest::load(dir.path()).unwrap();
        assert_eq!(m.version, "0.0.2-beta");
        assert_eq!(m.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["EditorHelper.dll", "runtimes/win-x64/native/e_sqlite3.dll"]);

        m.save(dir.path()).unwrap();
        let text = std::fs::read_to_string(path_for(dir.path())).unwrap();
        assert!(text.contains("\"Version\"") && text.contains("\"Sha256\""), "{text}");
    }

    #[test]
    fn build_hashes_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("lib")).unwrap();
        std::fs::write(dir.path().join("lib").join("a.dll"), b"abc").unwrap();
        let m = Manifest::build(dir.path(), "1.0").unwrap();
        assert_eq!(
            m.files,
            [ManifestFile { path: "lib/a.dll".into(), size: 3, sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into() }]
        );
    }
}
