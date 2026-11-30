//! Копирование файлов: плагины и скрипты — в стандартные папки редакторов, portable-
//! программы — в папку, выбранную пользователем. Для всех ресурсов одна логика: какие
//! файлы брать решают расширения цели (`TargetKind::payload_extensions`), куда класть —
//! найденная установка редактора. Исполняемые файлы, активаторы и скрипты Windows не
//! копируются в папки редакторов никогда.
//!
//! Папки редакторов лежат в Program Files: писать туда без прав администратора нельзя.
//! Тогда копирует отдельный процесс приложения, запущенный через UAC (`--eh-copy-worker`),
//! и он сам заново проверяет, что каждое назначение — внутри разрешённых папок Adobe,
//! а источник — внутри папки загрузок Editor Helper.

use crate::lang::t;
use crate::tf;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use eh_shared::build_info::{inspect_file, Severity};
use eh_shared::install_recipe::TargetKind;

use crate::install::downloader::safe_name;

pub const COPY_FLAG: &str = "--eh-copy-worker";

/// Папка назначения для цели. `editor_root` — папка установки редактора, `editor_version` —
/// её версия (для пользовательских пресетов), `documents`/`appdata` — папки профиля.
pub fn target_folder(
    kind: TargetKind,
    editor_root: Option<&Path>,
    editor_version: Option<&str>,
    title: &str,
    documents: &Path,
    appdata: &Path,
) -> Option<PathBuf> {
    let own = safe_name(title.trim());
    Some(match kind {
        TargetKind::AeScripts => editor_root?.join("Support Files").join("Scripts"),
        TargetKind::AeScriptUiPanels => editor_root?.join("Support Files").join("Scripts").join("ScriptUI Panels"),
        TargetKind::AePlugins => editor_root?.join("Support Files").join("Plug-ins").join(own),
        TargetKind::AePresets => documents.join("Adobe").join(format!("After Effects {}", editor_version?)).join("User Presets"),
        TargetKind::PsScripts => editor_root?.join("Presets").join("Scripts"),
        TargetKind::PsPlugins => editor_root?.join("Plug-ins").join(own),
        TargetKind::CepExtension => appdata.join("Adobe").join("CEP").join("extensions"),
    })
}

/// Файлы, которые никогда не копируются в папку редактора.
fn never_copy(rel: &Path) -> bool {
    let name = rel.to_string_lossy();
    let lower = name.to_lowercase();
    let parts: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect();
    if parts.iter().any(|p| p == "__macosx" || p == ".ds_store" || p.ends_with(".plugin")) {
        return true;
    }
    if [".exe", ".msi", ".bat", ".cmd", ".ps1", ".vbs", ".vbe", ".wsf", ".reg", ".scr", ".com", ".pif", ".hta", ".lnk", ".cpl"]
        .iter()
        .any(|e| lower.ends_with(e))
    {
        return true;
    }
    // Активаторы и подмены DLL (папка Crack и т. п.)
    inspect_file(&name).is_some_and(|f| f.severity == Severity::Block || f.reason.contains("активатор"))
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        // Ссылки и точки соединения не обходим: распакованное содержимое не выводит наружу
        let Ok(meta) = std::fs::symlink_metadata(&p) else { continue };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            walk(root, &p, out);
        } else if let Ok(rel) = p.strip_prefix(root) {
            out.push(rel.to_path_buf());
        }
    }
}

fn has_ext(p: &Path, exts: &[&str]) -> bool {
    let l = p.to_string_lossy().to_lowercase();
    exts.iter().any(|e| l.ends_with(e))
}

/// Что и куда копировать (пути относительно источника и назначения) + главные файлы,
/// по которым потом проверяется установка.
#[derive(Debug, Clone, PartialEq)]
pub struct Payload {
    pub pairs: Vec<(PathBuf, PathBuf)>,
    pub main: Vec<PathBuf>,
}

pub fn collect_payload(kind: TargetKind, source: &Path) -> Result<Payload, String> {
    let mut all = vec![];
    walk(source, source, &mut all);
    all.sort();
    let usable: Vec<PathBuf> = all.into_iter().filter(|r| !never_copy(r)).collect();
    if kind == TargetKind::CepExtension {
        // Расширение — папка с CSXS\manifest.xml целиком
        let manifest = usable
            .iter()
            .find(|r| {
                r.file_name().is_some_and(|n| n.eq_ignore_ascii_case("manifest.xml"))
                    && r.parent().and_then(|p| p.file_name()).is_some_and(|n| n.eq_ignore_ascii_case("CSXS"))
            })
            .ok_or(t("В архиве нет CEP-расширения (CSXS\\manifest.xml).", "The archive has no CEP extension (CSXS\\manifest.xml)."))?;
        let ext_root = manifest.parent().and_then(|p| p.parent()).map(Path::to_path_buf).unwrap_or_default();
        let name = if ext_root.as_os_str().is_empty() { PathBuf::from("extension") } else { PathBuf::from(ext_root.file_name().unwrap_or_default()) };
        let pairs: Vec<(PathBuf, PathBuf)> =
            usable.iter().filter(|r| r.starts_with(&ext_root)).map(|r| (r.clone(), name.join(r.strip_prefix(&ext_root).unwrap_or(r)))).collect();
        return Ok(Payload { main: vec![name.join("CSXS").join("manifest.xml")], pairs });
    }
    let exts = kind.payload_extensions();
    let main: Vec<&PathBuf> = usable.iter().filter(|r| has_ext(r, exts)).collect();
    if main.is_empty() {
        return Err(tf!(
            "В файлах нет {} — нечего копировать в папку редактора.",
            "The files contain no {} — nothing to copy to the editor folder.",
            exts.join(" / ")
        ));
    }
    // Общая папка главных файлов: всё в ней (без исполняемых) — части плагина
    let mut root = main[0].parent().map(Path::to_path_buf).unwrap_or_default();
    while !main.iter().all(|m| m.starts_with(&root)) {
        root = root.parent().map(Path::to_path_buf).unwrap_or_default();
    }
    let pairs: Vec<(PathBuf, PathBuf)> =
        usable.iter().filter(|r| r.starts_with(&root)).map(|r| (r.clone(), r.strip_prefix(&root).unwrap_or(r).to_path_buf())).collect();
    let main = main.iter().map(|m| m.strip_prefix(&root).unwrap_or(m).to_path_buf()).collect();
    Ok(Payload { pairs, main })
}

/// Portable: всё дерево, кроме активаторов и опасных файлов.
pub fn collect_tree(source: &Path) -> Vec<(PathBuf, PathBuf)> {
    let mut all = vec![];
    walk(source, source, &mut all);
    all.sort();
    all.into_iter()
        .filter(|r| {
            let name = r.to_string_lossy();
            !inspect_file(&name).is_some_and(|f| f.severity == Severity::Block || f.reason.contains("активатор"))
                && !r.components().any(|c| c.as_os_str().eq_ignore_ascii_case("__MACOSX"))
        })
        .map(|r| (r.clone(), r))
        .collect()
}

#[derive(Debug, PartialEq)]
pub enum CopyError {
    AccessDenied,
    Failed(String),
}

/// Копирует пары (полные пути). Уже скопированное при ошибке не откатывается: повтор
/// перезапишет те же файлы.
pub fn copy_files(pairs: &[(PathBuf, PathBuf)]) -> Result<(), CopyError> {
    for (src, dst) in pairs {
        let map = |e: std::io::Error| {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                CopyError::AccessDenied
            } else {
                CopyError::Failed(format!("«{}»: {e}", dst.display()))
            }
        };
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).map_err(map)?;
        }
        std::fs::copy(src, dst).map_err(map)?;
    }
    Ok(())
}

/// Можно ли писать в папку (или в ближайшую существующую над ней) без прав администратора.
pub fn needs_elevation(dir: &Path) -> bool {
    let mut probe = dir.to_path_buf();
    while !probe.exists() {
        match probe.parent() {
            Some(p) => probe = p.to_path_buf(),
            None => return false,
        }
    }
    let test = probe.join(format!(".eh-write-test-{}", std::process::id()));
    match std::fs::write(&test, b"") {
        Ok(()) => {
            let _ = std::fs::remove_file(&test);
            false
        }
        Err(e) => e.kind() == std::io::ErrorKind::PermissionDenied,
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CopyJob {
    pub pairs: Vec<(PathBuf, PathBuf)>,
    /// Язык сообщений: процесс с правами администратора не знает настроек приложения
    #[serde(default)]
    pub english: bool,
}

fn under(path: &Path, root: &Path) -> bool {
    let p = path.to_string_lossy().to_lowercase().replace('/', "\\");
    let r = root.to_string_lossy().to_lowercase().replace('/', "\\");
    !r.is_empty() && p.starts_with(&format!("{}\\", r.trim_end_matches('\\'))) && !p.contains("\\..\\") && !p.ends_with("\\..")
}

/// Разрешённые назначения копирования с правами администратора.
pub fn allowed_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> =
        ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"].iter().filter_map(|v| std::env::var(v).ok()).map(|p| PathBuf::from(p).join("Adobe")).collect();
    if let Ok(a) = std::env::var("APPDATA") {
        roots.push(PathBuf::from(a).join("Adobe").join("CEP").join("extensions"));
    }
    roots
}

/// Проверка задания для процесса с правами администратора: только из загрузок в папки Adobe.
pub fn validate_job(job: &CopyJob, sources_root: &Path, targets: &[PathBuf]) -> Result<(), String> {
    if job.pairs.is_empty() || job.pairs.len() > 5000 {
        return Err(t("Пустое или слишком большое задание.", "The job is empty or too large.").into());
    }
    for (src, dst) in &job.pairs {
        if !under(src, sources_root) {
            return Err(tf!("Источник вне папки загрузок: {}", "Source outside the downloads folder: {}", src.display()));
        }
        if !targets.iter().any(|t| under(dst, t)) {
            return Err(tf!("Назначение вне папок Adobe: {}", "Destination outside the Adobe folders: {}", dst.display()));
        }
        if never_copy(Path::new(dst.file_name().unwrap_or_default())) {
            return Err(tf!("Этот тип файла не копируется: {}", "This file type is not copied: {}", dst.display()));
        }
    }
    Ok(())
}

/// Точка входа процесса `--eh-copy-worker <job.json>`: код выхода 0 — скопировано.
pub fn run_copy_worker(job_path: &Path) -> i32 {
    let result_path = job_path.with_extension("result");
    let outcome = (|| -> Result<(), String> {
        let text = std::fs::read_to_string(job_path).map_err(|e| e.to_string())?;
        let job: CopyJob = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        crate::lang::set_english(job.english);
        validate_job(&job, &crate::paths::installs_root(), &allowed_roots())?;
        copy_files(&job.pairs).map_err(|e| match e {
            CopyError::AccessDenied => t("Нет доступа к папке назначения.", "No access to the destination folder.").to_string(),
            CopyError::Failed(m) => m,
        })
    })();
    let _ = std::fs::write(&result_path, outcome.as_ref().err().cloned().unwrap_or_else(|| "ok".into()));
    if outcome.is_ok() {
        0
    } else {
        1
    }
}

/// Копирование через процесс с правами администратора (окно UAC).
pub async fn copy_elevated(pairs: Vec<(PathBuf, PathBuf)>) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = crate::paths::installs_root().join(".jobs");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let job = dir.join(format!("copy-{}.json", uuid_like()));
    std::fs::write(&job, serde_json::to_string(&CopyJob { pairs, english: crate::lang::english() }).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let result = job.with_extension("result");
    let launched = crate::platform::process::start_elevated(&exe, &[COPY_FLAG, &job.display().to_string()]).map_err(|e| e.to_string())?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
    while launched.exit_code().is_none() && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    let answer = std::fs::read_to_string(&result).unwrap_or_else(|_| t("Копирование не завершилось.", "Copying did not finish.").into());
    let _ = std::fs::remove_file(&job);
    let _ = std::fs::remove_file(&result);
    if answer.trim() == "ok" {
        Ok(())
    } else {
        Err(answer)
    }
}

fn uuid_like() -> String {
    use rand::Rng;
    let n: u64 = rand::thread_rng().gen();
    format!("{n:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(root: &Path, rel: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, rel.as_bytes()).unwrap();
    }

    #[test]
    fn plugin_payload_skips_installers_and_cracks() {
        let d = tempfile::tempdir().unwrap();
        touch(d.path(), "Saber/Plugin/Saber.aex");
        touch(d.path(), "Saber/Plugin/Saber/presets/a.ffx");
        touch(d.path(), "Saber/Plugin/helper.dll");
        touch(d.path(), "Saber/Install.exe");
        touch(d.path(), "Saber/Crack/patch.dll");
        touch(d.path(), "__MACOSX/Saber/._Saber.aex");
        let p = collect_payload(TargetKind::AePlugins, d.path()).unwrap();
        let dst: Vec<String> = p.pairs.iter().map(|(_, b)| b.to_string_lossy().replace('\\', "/")).collect();
        assert_eq!(dst, ["Saber/presets/a.ffx", "Saber.aex", "helper.dll"]);
        assert_eq!(p.main, [PathBuf::from("Saber.aex")]);
        assert!(collect_payload(TargetKind::PsPlugins, d.path()).unwrap_err().contains(".8bf"));
    }

    #[test]
    fn scripts_and_cep() {
        let d = tempfile::tempdir().unwrap();
        touch(d.path(), "Rename v2/Rename.jsx");
        touch(d.path(), "Rename v2/lib/json2.js");
        touch(d.path(), "Rename v2/readme.txt");
        let p = collect_payload(TargetKind::AeScriptUiPanels, d.path()).unwrap();
        assert_eq!(p.main, [PathBuf::from("Rename.jsx")]);
        assert_eq!(p.pairs.len(), 3, "библиотеки скрипта едут вместе с ним");
        let c = tempfile::tempdir().unwrap();
        touch(c.path(), "pack/com.tool.panel/CSXS/manifest.xml");
        touch(c.path(), "pack/com.tool.panel/index.html");
        touch(c.path(), "pack/other.txt");
        let p = collect_payload(TargetKind::CepExtension, c.path()).unwrap();
        let dst: Vec<String> = p.pairs.iter().map(|(_, b)| b.to_string_lossy().replace('\\', "/")).collect();
        assert_eq!(dst, ["com.tool.panel/CSXS/manifest.xml", "com.tool.panel/index.html"]);
    }

    #[test]
    fn folders_and_worker_validation() {
        let root = PathBuf::from(r"C:\Program Files\Adobe\Adobe After Effects 2024");
        let docs = PathBuf::from(r"C:\Users\u\Documents");
        let app = PathBuf::from(r"C:\Users\u\AppData\Roaming");
        assert_eq!(
            target_folder(TargetKind::AeScriptUiPanels, Some(&root), None, "X", &docs, &app).unwrap(),
            root.join("Support Files\\Scripts\\ScriptUI Panels")
        );
        assert_eq!(
            target_folder(TargetKind::AePlugins, Some(&root), None, "Saber: 1.0", &docs, &app).unwrap(),
            root.join("Support Files\\Plug-ins\\Saber_ 1.0")
        );
        assert_eq!(target_folder(TargetKind::AePresets, None, Some("2024"), "X", &docs, &app).unwrap(), docs.join("Adobe\\After Effects 2024\\User Presets"));
        assert!(target_folder(TargetKind::AeScripts, None, None, "X", &docs, &app).is_none(), "без найденного редактора пути нет");

        let src = PathBuf::from(r"C:\Users\u\AppData\Local\EditorHelper\installs");
        let targets = vec![PathBuf::from(r"C:\Program Files\Adobe")];
        let ok = CopyJob { pairs: vec![(src.join(r"x\extract\a.jsx"), root.join(r"Support Files\Scripts\a.jsx"))], english: false };
        assert!(validate_job(&ok, &src, &targets).is_ok());
        for (s, t) in [
            (src.join("a.jsx"), PathBuf::from(r"C:\Windows\System32\a.jsx")),
            (PathBuf::from(r"C:\Temp\a.jsx"), root.join("a.jsx")),
            (src.join("a.jsx"), PathBuf::from(r"C:\Program Files\Adobe\..\Windows\a.jsx")),
            (src.join("a.exe"), root.join("a.exe")),
            (src.join("a.jsx"), PathBuf::from(r"C:\Program Files\AdobeEvil\a.jsx")),
        ] {
            assert!(validate_job(&CopyJob { pairs: vec![(s.clone(), t.clone())], english: false }, &src, &targets).is_err(), "{s:?} → {t:?}");
        }
    }

    #[test]
    fn copy_and_elevation_probe() {
        let d = tempfile::tempdir().unwrap();
        touch(d.path(), "src/a.jsx");
        let dst = d.path().join("dst/sub/a.jsx");
        copy_files(&[(d.path().join("src/a.jsx"), dst.clone())]).unwrap();
        assert!(dst.is_file());
        assert!(!needs_elevation(&d.path().join("not/yet/created")));
    }
}
