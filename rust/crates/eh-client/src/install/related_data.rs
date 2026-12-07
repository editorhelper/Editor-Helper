//! Данные программы вне её папки — для полного удаления. Папка программы, ярлыки и записи
//! реестра убираются ручным удалением, а настройки, кэш и файлы пользователя конкретной
//! версии лежат в AppData, «Документах» и HKCU: после удаления новая установка той же
//! версии подхватывала старые настройки.
//!
//! Находится только то, что однозначно относится к этой версии. Общие данные Adobe
//! (Common, CEP, медиакэш), настройки других версий и других программ не трогаются — они
//! перечисляются как остающиеся. Ничего не удаляется без отдельной галочки пользователя.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::lang::t;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// Настройки и кэш этой версии
    Settings,
    /// Пресеты, библиотеки и другие файлы пользователя этой версии
    UserFiles,
    /// Общее с другими версиями и программами: только показать
    Shared,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub kind: Kind,
    /// Папка на диске
    #[serde(default)]
    pub path: Option<PathBuf>,
    /// Ветка HKCU (без «HKCU\»)
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub bytes: u64,
}

impl Item {
    pub fn display(&self) -> String {
        match (&self.path, &self.key) {
            (Some(p), _) => p.display().to_string(),
            (None, Some(k)) => format!("HKCU\\{k}"),
            _ => String::new(),
        }
    }
}

/// Где искать. `Roots::system()` — папки этого пользователя.
#[derive(Debug, Clone, Default)]
pub struct Roots {
    pub roaming: Option<PathBuf>,
    pub local: Option<PathBuf>,
    pub documents: Option<PathBuf>,
    pub public_documents: Option<PathBuf>,
    pub program_data: Option<PathBuf>,
    /// Имена подключей ветки HKCU (None — реестр не смотреть)
    pub subkeys: Option<fn(&str) -> Vec<String>>,
}

impl Roots {
    pub fn system() -> Roots {
        use crate::platform::known_folders as kf;
        Roots {
            roaming: kf::roaming_app_data(),
            local: kf::local_app_data(),
            documents: kf::documents(),
            public_documents: kf::public().map(|p| p.join("Documents")),
            program_data: kf::program_data(),
            subkeys: Some(reg::subkeys),
        }
    }

    fn all(&self) -> Vec<&PathBuf> {
        [&self.roaming, &self.local, &self.documents, &self.public_documents, &self.program_data].into_iter().flatten().collect()
    }
}

/// Редактор Adobe с данными по версиям.
struct Adobe {
    /// Как программа названа в заголовке карточки и в имени папки
    word: &'static str,
    /// Папка настроек в Roaming\Adobe и ветка в HKCU\Software\Adobe
    settings: &'static str,
    /// Номер версии по году: до 2022 года у каждой программы своя нумерация
    major: fn(i64) -> i64,
}

const ADOBE: [Adobe; 3] = [
    Adobe { word: "after effects", settings: "After Effects", major: |y| if y <= 2021 { y - 2003 } else { y - 2000 } },
    Adobe { word: "premiere pro", settings: "Premiere Pro", major: |y| if y <= 2021 { y - 2006 } else { y - 2000 } },
    Adobe { word: "media encoder", settings: "Adobe Media Encoder", major: |y| if y <= 2021 { y - 2006 } else { y - 2000 } },
];

fn year_in(name: &str) -> Option<i64> {
    let chars: Vec<char> = name.chars().collect();
    (0..chars.len().saturating_sub(3)).find_map(|i| {
        let digits = chars[i..i + 4].iter().all(char::is_ascii_digit);
        let alone = (i == 0 || !chars[i - 1].is_ascii_digit()) && chars.get(i + 4).is_none_or(|c| !c.is_ascii_digit());
        let year: i64 = chars[i..i + 4].iter().collect::<String>().parse().ok()?;
        (digits && alone && (2013..=2099).contains(&year)).then_some(year)
    })
}

/// «25.6» — версия 25: имя папки или ключа вида <номер>.<число>.
fn of_major(name: &str, major: i64) -> bool {
    name.split_once('.').is_some_and(|(a, b)| a.parse::<i64>() == Ok(major) && !b.is_empty() && b.chars().all(|c| c.is_ascii_digit()))
}

fn dir_size(p: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![p.to_path_buf()];
    let mut seen = 0;
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            seen += 1;
            // размер — для подписи: огромные кэши не обходим до конца
            if seen > 200_000 {
                return total;
            }
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(e.path()),
                Ok(t) if t.is_file() => total += e.metadata().map(|m| m.len()).unwrap_or(0),
                _ => {}
            }
        }
    }
    total
}

/// Настоящая папка, не ссылка: по ссылке удаление ушло бы в чужое место.
fn real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

fn folder(kind: Kind, p: PathBuf) -> Option<Item> {
    real_dir(&p).then(|| Item { kind, bytes: dir_size(&p), path: Some(p), key: None })
}

fn versioned(kind: Kind, base: PathBuf, major: i64) -> Vec<Item> {
    let Ok(rd) = std::fs::read_dir(&base) else { return vec![] };
    let mut found: Vec<Item> = rd.flatten().filter(|e| of_major(&e.file_name().to_string_lossy(), major)).filter_map(|e| folder(kind, e.path())).collect();
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

/// Данные версии `title` (название карточки или папки программы, например «Adobe After
/// Effects 2021»). `exe_major` — старший номер версии главного EXE, если папка ещё на месте.
pub fn find(title: &str, folder_name: Option<&str>, exe_major: Option<i64>, roots: &Roots) -> Vec<Item> {
    let names: Vec<String> = [folder_name.map(str::to_string), Some(title.to_string())].into_iter().flatten().collect();
    let lower: Vec<String> = names.iter().map(|n| n.to_lowercase()).collect();
    let mut items = vec![];
    if let Some(app) = ADOBE.iter().find(|a| lower.iter().any(|n| crate::card_versions::contains_whole(n, a.word))) {
        let year = names.iter().find_map(|n| year_in(n));
        let major = exe_major.or(year.map(app.major));
        if let Some(major) = major {
            if let Some(r) = &roots.roaming {
                items.extend(versioned(Kind::Settings, r.join("Adobe").join(app.settings), major));
            }
            if let Some(list) = roots.subkeys {
                let base = format!("Software\\Adobe\\{}", app.settings);
                let mut keys: Vec<String> = list(&base).into_iter().filter(|k| of_major(k, major)).collect();
                keys.sort();
                items.extend(keys.into_iter().map(|k| Item { kind: Kind::Settings, path: None, key: Some(format!("{base}\\{k}")), bytes: 0 }));
            }
            // у Premiere Pro и Media Encoder профиль лежит в «Документах» по номеру версии
            if app.word != "after effects" {
                if let Some(d) = &roots.documents {
                    items.extend(versioned(Kind::UserFiles, d.join("Adobe").join(app.settings), major));
                }
            }
        }
        // After Effects: «Документы\Adobe\After Effects <год>» и общая папка с обучением
        if let (Some(year), true) = (year.or(exe_major.and_then(|m| (m >= 22).then_some(2000 + m))), app.word == "after effects") {
            let name = format!("After Effects {year}");
            items.extend(roots.public_documents.iter().filter_map(|d| folder(Kind::Settings, d.join("Adobe").join(&name))));
            items.extend(roots.documents.iter().filter_map(|d| folder(Kind::UserFiles, d.join("Adobe").join(&name))));
        }
        items.extend(roots.roaming.iter().filter_map(|r| folder(Kind::Shared, r.join("Adobe").join("Common"))));
        return items;
    }
    if let Some(year) = lower.iter().any(|n| crate::card_versions::contains_whole(n, "photoshop")).then(|| names.iter().find_map(|n| year_in(n))).flatten() {
        items.extend(roots.roaming.iter().filter_map(|r| folder(Kind::Settings, r.join("Adobe").join(format!("Adobe Photoshop {year}")))));
        return items;
    }
    // остальные программы: папка с точным названием программы в AppData и ProgramData
    for base in [&roots.roaming, &roots.local, &roots.program_data].into_iter().flatten() {
        for n in &names {
            let plain = n.trim() == n && n.chars().filter(|c| c.is_alphanumeric()).count() >= 3 && !n.contains(['\\', '/', ':']) && n != "." && n != "..";
            let p = base.join(n);
            if plain && !items.iter().any(|i: &Item| i.path.as_deref() == Some(p.as_path())) {
                items.extend(folder(Kind::Settings, p));
            }
        }
    }
    items
}

/// Пункт можно удалить: он есть в свежем перечне, лежит строго внутри папки данных
/// пользователя и не общий.
fn allowed(item: &Item, fresh: &[Item], roots: &Roots) -> bool {
    if item.kind == Kind::Shared || !fresh.iter().any(|f| f.path == item.path && f.key == item.key && f.kind == item.kind) {
        return false;
    }
    match (&item.path, &item.key) {
        (Some(p), None) => {
            let plain = p.is_absolute() && p.components().all(|c| !matches!(c, std::path::Component::ParentDir | std::path::Component::CurDir));
            plain && real_dir(p) && roots.all().iter().any(|r| p.strip_prefix(r).is_ok_and(|rest| rest.components().count() >= 1))
        }
        (None, Some(k)) => {
            let parts: Vec<&str> = k.split('\\').collect();
            parts.len() == 4 && parts[0].eq_ignore_ascii_case("Software") && parts[1].eq_ignore_ascii_case("Adobe") && parts.iter().all(|p| !p.is_empty() && *p != "..")
        }
        _ => false,
    }
}

/// Удаляет отмеченное; перечень сверяется со свежим поиском. (удалено, не удалось)
pub fn delete(items: &[Item], fresh: &[Item], roots: &Roots) -> (Vec<String>, Vec<String>) {
    let (mut removed, mut failed) = (vec![], vec![]);
    for item in items {
        let name = item.display();
        if !allowed(item, fresh, roots) {
            failed.push(format!("{name}: {}", t("пункт не относится к этой версии программы", "the item does not belong to this program version")));
            continue;
        }
        if let Some(p) = &item.path {
            let mut errors = vec![];
            super::manual_uninstall::delete_tree(p, &mut errors);
            match errors.first() {
                None => removed.push(name),
                Some((file, e)) => failed.push(format!("{name}: {} ({})", e, file.display())),
            }
        } else if let Some(k) = &item.key {
            match reg::delete(k) {
                Ok(()) => removed.push(name),
                Err(e) => failed.push(format!("{name}: {e}")),
            }
        }
    }
    (removed, failed)
}

#[cfg(windows)]
mod reg {
    pub fn subkeys(base: &str) -> Vec<String> {
        let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
        hkcu.open_subkey(base).map(|k| k.enum_keys().flatten().collect()).unwrap_or_default()
    }

    pub fn delete(key: &str) -> std::io::Result<()> {
        let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
        match hkcu.delete_subkey_all(key) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }
}

#[cfg(not(windows))]
mod reg {
    pub fn subkeys(_base: &str) -> Vec<String> {
        vec![]
    }
    pub fn delete(_key: &str) -> std::io::Result<()> {
        Ok(())
    }
}
