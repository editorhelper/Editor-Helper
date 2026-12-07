//! Удаление (перенос `UninstallEngine.cs`): только файлы, поставленные установщиком (по
//! манифесту), ярлыки, запись «Программ и компонентов» и ссылки `editorhelper:` этой копии
//! (их пишет приложение для уведомлений). Свои файлы пользователя в папке
//! приложения и его данные в %LOCALAPPDATA%\EditorHelper не трогаются.

use eh_shared::lang::t;
use std::path::{Path, PathBuf};

use crate::engine::{self, Progress, UNINSTALLER_NAME};
use crate::manifest::Manifest;
use crate::{path_safe, sys};

pub struct UninstallOptions {
    pub registry_key: String,
    pub close_running_app: bool,
    pub remove_shortcuts: bool,
    pub desktop_dir: Option<PathBuf>,
    pub start_menu_dir: Option<PathBuf>,
    /// Отложенно удалить папку uninstall вместе с работающим деинсталлятором.
    pub schedule_self_delete: bool,
}

impl Default for UninstallOptions {
    fn default() -> Self {
        UninstallOptions {
            registry_key: sys::DEFAULT_REGISTRY_KEY.into(),
            close_running_app: true,
            remove_shortcuts: true,
            desktop_dir: None,
            start_menu_dir: None,
            schedule_self_delete: true,
        }
    }
}

impl UninstallOptions {
    /// Те же переопределения для проверок, что у установки.
    pub fn with_test_overrides(mut self) -> Self {
        if let Some(key) = engine::test_registry_key() {
            self.registry_key = key;
        }
        self.desktop_dir = engine::env_path("EH_SETUP_DESKTOP_DIR").or(self.desktop_dir);
        self.start_menu_dir = engine::env_path("EH_SETUP_PROGRAMS_DIR").or(self.start_menu_dir);
        self
    }
}

#[derive(Debug, Default)]
pub struct UninstallResult {
    pub removed: usize,
    /// Занятые файлы: остаются до перезагрузки.
    pub failed: Vec<PathBuf>,
}

pub struct Uninstaller {
    o: UninstallOptions,
}

impl Uninstaller {
    pub fn new(o: UninstallOptions) -> Uninstaller {
        Uninstaller { o }
    }

    /// Папка установленного приложения или None.
    pub fn find_install(&self) -> Option<PathBuf> {
        sys::find_registered(&self.o.registry_key).map(|r| r.folder).filter(|f| f.join("EditorHelper.exe").is_file())
    }

    pub fn uninstall(&self, folder: Option<&Path>, progress: &dyn Fn(Progress)) -> UninstallResult {
        let report = |percent: i32, stage: &str| progress(Progress { percent, stage: Some(stage.into()), file: None });
        let mut result = UninstallResult::default();

        report(-1, t("Завершение приложения…", "Closing the app…"));
        if let (Some(f), true) = (folder, self.o.close_running_app) {
            sys::close_running_app(&f.join("EditorHelper.exe"), 4000);
        }
        if let Some(f) = folder {
            report(-1, t("Удаление файлов…", "Removing files…"));
            delete_app_files(f, &report, &mut result);
        }
        if self.o.remove_shortcuts {
            report(-1, t("Удаление ярлыков…", "Removing shortcuts…"));
            let desktop = self.o.desktop_dir.clone().unwrap_or_else(sys::desktop_dir);
            let menu = self.o.start_menu_dir.clone().unwrap_or_else(sys::programs_dir);
            delete_shortcuts(&desktop, &menu);
        }
        // Запись убираем последней и только если файлы ушли: иначе программа пропала бы
        // из списка, оставив на диске то, что не стёрлось
        report(100, t("Удаление записи из списка программ…", "Removing the entry from the list of programs…"));
        if result.failed.is_empty() {
            sys::delete_registration(&self.o.registry_key);
            if let Some(f) = folder {
                sys::delete_app_links(f);
            }
        }
        if let Some(f) = folder {
            // В папке uninstall — запущенный сейчас exe: сам себя он не удалит
            let uninstall = f.join("uninstall");
            if self.o.schedule_self_delete && uninstall.is_dir() {
                sys::schedule_self_delete(&uninstall, f);
            } else {
                delete_empty_tree(f, None);
            }
        }
        result
    }
}

fn delete_app_files(folder: &Path, report: &dyn Fn(i32, &str), result: &mut UninstallResult) {
    let files: Vec<PathBuf> = match Manifest::load(folder) {
        Some(m) => m.files.iter().filter_map(|f| path_safe::combine(folder, &f.path).ok()).collect(),
        None => legacy_files(folder),
    };
    // uninstall\* удалит скрипт самоудаления: файлы заняты работающим деинсталлятором
    let uninstall = folder.join("uninstall");
    let total = files.len().max(1);
    for (i, file) in files.iter().enumerate() {
        if !file.starts_with(&uninstall) && file.is_file() {
            match std::fs::remove_file(file) {
                Ok(()) => result.removed += 1,
                Err(_) => result.failed.push(file.clone()),
            }
        }
        report(((i + 1) * 100 / total) as i32, t("Удаление файлов…", "Removing files…"));
    }
    // Остатки прерванной установки
    engine::finish_cleanup(folder);
    delete_empty_tree(folder, Some(&uninstall));
}

/// Установка без манифеста: известные расширения сборки, чужие файлы не трогаем.
fn legacy_files(folder: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if let Some(ext) = p.extension().map(|e| e.to_string_lossy().to_lowercase()) {
                if matches!(ext.as_str(), "exe" | "dll" | "json" | "deps" | "config" | "txt") {
                    out.push(p);
                }
            }
        }
    }
    walk(folder, &mut out);
    out
}

fn delete_shortcuts(desktop: &Path, programs: &Path) {
    let _ = std::fs::remove_file(desktop.join("Editor Helper.lnk"));
    let menu = programs.join("Editor Helper");
    let _ = std::fs::remove_file(menu.join("Editor Helper.lnk"));
    let _ = std::fs::remove_file(menu.join("Удалить Editor Helper.lnk"));
    let _ = std::fs::remove_dir(&menu); // только пустая
}

/// Пустые подпапки снизу вверх и сам корень. Папки с чужими файлами остаются.
pub fn delete_empty_tree(root: &Path, keep: Option<&Path>) {
    fn walk(dir: &Path, keep: Option<&Path>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() && keep.is_none_or(|k| !p.starts_with(k)) {
                walk(&p, keep);
                let _ = std::fs::remove_dir(&p);
            }
        }
    }
    walk(root, keep);
    if keep.is_none() {
        let _ = std::fs::remove_dir(root);
    }
}

/// Деинсталлятор — копия установщика в `uninstall` рядом с манифестом.
pub fn is_uninstaller_copy(exe: &Path) -> bool {
    exe.parent().is_some_and(|dir| {
        dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("uninstall"))
            && dir.join(crate::manifest::FILE_NAME).is_file()
            && exe.file_name().is_some_and(|n| n.eq_ignore_ascii_case(UNINSTALLER_NAME))
    })
}
