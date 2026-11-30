//! Ручное удаление — запасной путь, когда у программы нет рабочего деинсталлятора или он
//! закрылся, а программа осталась. Убирается только то, что однозначно принадлежит ей:
//!
//! - папка установки — из записи Windows (InstallLocation), а если записи нет (сборки,
//!   которые не регистрируют себя, например After Effects без Creative Cloud) — папка, по
//!   которой Editor Helper нашёл программу. Папка проходит проверки: не корень диска, не
//!   системная и не общая (Program Files, AppData, Common Files, общие компоненты Adobe),
//!   внутри нет других программ из «Установленных приложений», и в ней действительно лежат
//!   исполняемые файлы;
//! - запись в «Установленных приложениях» и собственные ключи программы, которые указывают
//!   в её папку (у редакторов Adobe — `HKLM\SOFTWARE\Adobe\<программа>\<версия>`);
//! - ярлыки на рабочем столе и в меню «Пуск», которые ведут в эту папку.
//!
//! Пользовательские файлы внутри папки программы (плагины, скрипты, пресеты, шаблоны,
//! проекты) по умолчанию остаются на месте — удалить их можно только отдельной галочкой.
//!
//! Ничего не стирается насовсем: папка переносится в резервную копию
//! (`%LOCALAPPDATA%\EditorHelper\Backups`), ключи реестра сохраняются файлами .reg, ярлыки —
//! копиями. Настройки и проекты пользователя (AppData, «Документы») не трогаются — найденные
//! папки перечисляются в отчёте. Службы, драйверы и общие библиотеки ручное удаление не
//! убирает, и окно об этом предупреждает. Пользователь видит перечень и может снять любой
//! пункт. Если нужны права администратора, работу делает процесс через UAC, который заново
//! сверяет каждый пункт с реестром и диском.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::lang::t;
use crate::platform::registry::UninstallEntry;
use crate::tf;

pub const WORKER_FLAG: &str = "--eh-manual-uninstall-worker";
const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";

/// Общие компоненты Adobe: их ставит и обновляет Creative Cloud для всех программ сразу.
const SHARED_ADOBE: &[&str] = &[
    "adobe",
    "adobe creative cloud",
    "adobe creative cloud experience",
    "adobe desktop common",
    "adobe sync",
    "adobe genuine service",
    "adobe application manager",
    "adobe pcd",
    "oobe",
    "uxp",
    "cep",
    "coresyncextension",
];

/// Ключ записи в «Установленных приложениях».
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryKey {
    /// HKLM (для всех пользователей), иначе HKCU
    pub machine: bool,
    /// 32-битный раздел HKLM (WOW6432Node)
    pub view32: bool,
    pub name: String,
}

impl RegistryKey {
    pub fn of(e: &UninstallEntry) -> RegistryKey {
        RegistryKey { machine: !e.per_user, view32: !e.per_user && e.view32, name: e.key.clone() }
    }

    /// Путь для reg.exe (раздел выбирается ключом /reg:32 или /reg:64).
    fn reg_path(&self) -> String {
        format!("{}\\{UNINSTALL}\\{}", if self.machine { "HKLM" } else { "HKCU" }, self.name)
    }

    /// Как запись выглядит в редакторе реестра.
    pub fn display(&self) -> String {
        if self.view32 {
            format!(r"HKLM\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\{}", self.name)
        } else {
            self.reg_path()
        }
    }

    fn valid(&self) -> bool {
        let n = self.name.as_str();
        !n.trim().is_empty() && n.trim() == n && !n.contains(['\\', '/', '\0']) && n.len() < 256 && n != "." && n != ".."
    }
}

/// Программы Adobe, чьи ключи `HKLM\SOFTWARE\Adobe\<программа>\<версия>` с InstallPath
/// указывают в папку установки.
const ADOBE_PRODUCT_KEYS: &[&str] = &["After Effects", "Premiere Pro", "Photoshop", "Illustrator", "Media Encoder", "Audition", "Character Animator"];

/// Собственный ключ программы в HKLM (64-битный раздел), например
/// `SOFTWARE\Adobe\After Effects\18.0`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProductKey {
    pub path: String,
}

impl ProductKey {
    /// Только `SOFTWARE\Adobe\<известная программа>\<номер версии>`.
    fn valid(&self) -> bool {
        let Some(rest) = self.path.strip_prefix(r"SOFTWARE\Adobe\") else { return false };
        let Some((app, version)) = rest.rsplit_once('\\') else { return false };
        ADOBE_PRODUCT_KEYS.contains(&app) && !version.is_empty() && version.len() <= 16 && version.chars().all(|c| c.is_ascii_digit() || c == '.')
    }

    pub fn display(&self) -> String {
        format!(r"HKLM\{}", self.path)
    }
}

/// Папки, которые считаются пользовательскими внутри папки программы.
const USER_CONTENT_DIRS: &[&str] = &["plug-ins", "plugins", "scripts", "presets", "user presets", "templates", "luts"];
/// Файлы проектов и пресетов: остаются на месте, где бы ни лежали в папке программы.
/// Скрипты (.jsx) сюда не входят: вне папки Scripts это обычно части самой программы
/// (у After Effects — десятки в её расширениях CEP).
const USER_CONTENT_EXT: &[&str] = &["aep", "aepx", "aet", "ffx", "prproj", "mogrt"];

/// Где искать и что беречь. `Env::system()` — настоящие папки этого компьютера.
#[derive(Debug, Clone, Default)]
pub struct Env {
    /// Нельзя удалить ни эти папки, ни папки над ними
    pub protected: Vec<PathBuf>,
    /// Editor Helper и его данные: нельзя ни внутри, ни над
    pub own: Vec<PathBuf>,
    /// Папка Windows: внутри неё не удаляется ничего
    pub system: Vec<PathBuf>,
    /// Папки, куда без прав администратора не ставят: запись HKCU не может указывать туда
    pub machine_only: Vec<PathBuf>,
    /// Рабочие столы и меню «Пуск»
    pub shortcut_dirs: Vec<PathBuf>,
    /// Где лежат настройки и проекты пользователя (только сообщаем, не трогаем)
    pub user_dirs: Vec<PathBuf>,
    /// Куда складываются резервные копии
    pub backups: PathBuf,
    /// Собственные ключи программ в реестре, указывающие в папку (None — не искать)
    pub product_keys: Option<fn(&Path) -> Vec<ProductKey>>,
}

impl Env {
    pub fn system() -> Env {
        use crate::platform::known_folders as kf;
        let var = |v: &str| std::env::var_os(v).map(PathBuf::from).filter(|p| p.is_absolute());
        let mut protected: Vec<PathBuf> = [
            kf::windows(),
            kf::system(),
            kf::program_files(),
            kf::program_files_x86(),
            kf::program_files_common(),
            kf::program_files_common_x86(),
            kf::program_data(),
            kf::profile(),
            kf::public(),
            kf::roaming_app_data(),
            kf::local_app_data(),
            kf::user_program_files(),
            kf::desktop(),
            kf::public_desktop(),
            kf::documents(),
            kf::downloads(),
            kf::pictures(),
            kf::videos(),
            kf::music(),
            kf::start_menu(),
            kf::common_start_menu(),
            kf::programs(),
            kf::common_programs(),
        ]
        .into_iter()
        .flatten()
        .collect();
        for v in ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "CommonProgramFiles", "CommonProgramFiles(x86)", "ProgramData", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "PUBLIC", "TEMP"] {
            protected.extend(var(v));
        }
        // C:\Users — над всеми профилями
        if let Some(users) = kf::profile().and_then(|p| p.parent().map(Path::to_path_buf)) {
            protected.push(users);
        }
        let machine_only = [kf::windows(), kf::program_files(), kf::program_files_x86(), kf::program_data()].into_iter().flatten().collect();
        Env {
            protected,
            own: vec![crate::paths::root(), crate::paths::user_data()],
            system: [kf::windows(), var("SystemRoot")].into_iter().flatten().collect(),
            machine_only,
            shortcut_dirs: [kf::desktop(), kf::public_desktop(), kf::programs(), kf::common_programs()].into_iter().flatten().collect(),
            user_dirs: [kf::roaming_app_data(), kf::local_app_data(), kf::documents()].into_iter().flatten().collect(),
            backups: crate::paths::user_data().join("Backups"),
            product_keys: Some(reg::product_keys),
        }
    }
}

/// Папка программы, которую можно удалить.
#[derive(Debug, Clone, PartialEq)]
pub struct FolderInfo {
    pub path: PathBuf,
    pub files: u64,
    pub bytes: u64,
}

/// Что найдено для ручного удаления — до выбора пользователя.
#[derive(Debug, Clone, PartialEq)]
pub struct ManualPlan {
    pub program: String,
    /// Запись в «Установленных приложениях»; None — программа себя не зарегистрировала
    pub entry: Option<RegistryKey>,
    /// Собственные ключи программы в реестре, указывающие в её папку
    pub product_keys: Vec<ProductKey>,
    pub folder: Option<FolderInfo>,
    /// Почему папки нет в перечне (не указана, уже удалена, небезопасна)
    pub folder_note: Option<String>,
    pub shortcuts: Vec<PathBuf>,
    /// Пользовательские файлы внутри папки программы: без отдельной галочки остаются
    pub user_content: Vec<PathBuf>,
    /// Данные пользователя вне папки программы, которые остаются на месте
    pub kept: Vec<PathBuf>,
}

/// Пункты, которые пользователь оставил отмеченными.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub folder: bool,
    pub registry: bool,
    pub shortcuts: bool,
    /// Удалить и пользовательские файлы внутри папки программы
    pub user_content: bool,
}

/// Задание на удаление (и для процесса с правами администратора).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub program: String,
    pub entry: Option<RegistryKey>,
    #[serde(default)]
    pub product_keys: Vec<ProductKey>,
    pub folder: Option<PathBuf>,
    /// Что внутри папки остаётся на месте
    #[serde(default)]
    pub keep_inside: Vec<PathBuf>,
    pub registry: bool,
    pub shortcuts: Vec<PathBuf>,
    pub kept: Vec<PathBuf>,
    pub backup: PathBuf,
    /// Язык отчёта: процесс с правами администратора не знает настроек приложения
    #[serde(default)]
    pub english: bool,
}

/// Итог: что удалено, что нет и почему, что оставлено, где копия.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub removed: Vec<String>,
    pub failed: Vec<String>,
    pub skipped: Vec<String>,
    pub kept: Vec<String>,
    pub backup: Option<PathBuf>,
    /// Часть файлов занята: после перезагрузки удаление можно повторить
    #[serde(default)]
    pub reboot: bool,
    /// Повторная проверка всё ещё находит программу
    #[serde(default)]
    pub still_detected: bool,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.failed.is_empty() && !self.removed.is_empty() && !self.still_detected
    }

    pub fn text(&self) -> String {
        let mut s = String::new();
        let mut list = |title: &str, items: &[String]| {
            if !items.is_empty() {
                if !s.is_empty() {
                    s += "\n\n";
                }
                s += title;
                for i in items {
                    s += "\n• ";
                    s += i;
                }
            }
        };
        list(t("Удалено:", "Removed:"), &self.removed);
        list(t("Не удалось:", "Failed:"), &self.failed);
        list(t("Не тронуто:", "Left untouched:"), &self.skipped);
        list(t("Данные пользователя остались на месте:", "User data was left in place:"), &self.kept);
        if let Some(b) = &self.backup {
            s += &tf!("\n\nРезервная копия:\n{}", "\n\nBackup:\n{}", b.display());
        }
        if self.still_detected {
            s += t(
                "\n\nПрограмма по-прежнему обнаруживается: часть её файлов осталась на компьютере.",
                "\n\nThe program is still detected: some of its files remain on the computer.",
            );
        }
        if self.reboot {
            s += t(
                "\n\nЧасть файлов занята другой программой. Перезагрузите компьютер и повторите удаление.",
                "\n\nSome files are in use by another program. Restart the computer and run the removal again.",
            );
        } else if !self.removed.is_empty() {
            s += t("\n\nПерезагрузка не требуется.", "\n\nNo restart is needed.");
        }
        s
    }
}

// ------------------------------------------------------------------ пути

fn norm(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    s.trim_end_matches('\\').to_lowercase()
}

fn same(a: &Path, b: &Path) -> bool {
    let (a, b) = (norm(a), norm(b));
    !a.is_empty() && a == b
}

/// `child` лежит внутри `parent` (не совпадает с ней).
fn inside(child: &Path, parent: &Path) -> bool {
    let (c, p) = (norm(child), norm(parent));
    !p.is_empty() && c.starts_with(&format!("{p}\\"))
}

fn plain(p: &Path) -> bool {
    p.is_absolute() && !p.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir))
}

/// EXE из командной строки («"C:\App\unins000.exe" /S», «C:\App\uninstall.exe -x»).
fn exe_in_command(raw: &str) -> Option<PathBuf> {
    let raw = crate::platform::registry::expand_env(raw.trim());
    let exe = match raw.strip_prefix('"') {
        Some(rest) => rest.split('"').next()?.to_string(),
        None => {
            let i = raw.to_lowercase().find(".exe")?;
            raw[..i + 4].to_string()
        }
    };
    let p = PathBuf::from(exe.trim());
    plain(&p).then_some(p)
}

/// Папка программы по записи: InstallLocation, а если её нет — папка деинсталлятора, но
/// только когда главный EXE лежит в ней же (два признака совпали).
pub fn folder_of(e: &UninstallEntry) -> Option<PathBuf> {
    if let Some(l) = e.location.clone().filter(|l| !l.as_os_str().is_empty()) {
        return Some(l);
    }
    let dir = e.uninstall_string.as_deref().and_then(exe_in_command)?.parent()?.to_path_buf();
    e.icon_exe.as_ref().is_some_and(|i| inside(i, &dir)).then_some(dir)
}

/// Почему эту папку удалять нельзя (None — можно). `entry` — запись программы, если она есть.
fn refusal(folder: &Path, entry: Option<&UninstallEntry>, entries: &[UninstallEntry], env: &Env) -> Option<String> {
    if !plain(folder) {
        return Some(t("путь к папке записан с ошибкой", "the folder path is malformed").into());
    }
    let parts: Vec<String> = folder.components().filter_map(|c| if let Component::Normal(n) = c { Some(n.to_string_lossy().to_lowercase()) } else { None }).collect();
    if parts.len() < 2 {
        return Some(t("папка лежит слишком близко к корню диска", "the folder is too close to the root of the drive").into());
    }
    for p in &env.protected {
        if same(folder, p) || inside(p, folder) {
            return Some(tf!("это системная или общая папка ({})", "it is a system or shared folder ({})", p.display()));
        }
    }
    for p in &env.own {
        if same(folder, p) || inside(p, folder) || inside(folder, p) {
            return Some(t("в ней находится Editor Helper или его данные", "it contains Editor Helper or its data").into());
        }
    }
    if env.system.iter().any(|w| same(folder, w) || inside(folder, w)) {
        return Some(t("папка внутри Windows", "the folder is inside Windows").into());
    }
    if parts.iter().any(|p| p == "common files") {
        return Some(t("это общие компоненты (Common Files), ими пользуются и другие программы", "these are shared components (Common Files) that other programs use too").into());
    }
    if parts.last().is_some_and(|l| SHARED_ADOBE.contains(&l.as_str())) || parts.iter().skip(1).any(|p| p != "adobe" && SHARED_ADOBE.contains(&p.as_str())) {
        return Some(t("это общие компоненты Adobe, ими пользуются и другие программы Adobe", "these are shared Adobe components that other Adobe programs use too").into());
    }
    if entry.and_then(|e| e.uninstall_string.as_deref()).is_some_and(|u| u.to_lowercase().contains("adobe desktop common")) {
        return Some(t("программой управляет Adobe Creative Cloud — удалите её в Creative Cloud", "the program is managed by Adobe Creative Cloud — remove it in Creative Cloud").into());
    }
    if entry.is_some_and(|e| e.per_user) && env.machine_only.iter().any(|m| same(folder, m) || inside(folder, m)) {
        return Some(t("запись текущего пользователя указывает на защищённую папку", "a per-user entry points to a protected folder").into());
    }
    let me = entry.map(RegistryKey::of);
    for e in entries {
        if me.as_ref() == Some(&RegistryKey::of(e)) || entry.is_some_and(|x| e.name == x.name) {
            continue;
        }
        let spots = [e.location.clone(), e.icon_exe.clone()];
        if spots.iter().flatten().any(|s| plain(s) && (same(s, folder) || inside(s, folder))) {
            return Some(tf!("в ней установлена и другая программа — «{}»", "another program is installed there too — “{}”", e.name));
        }
    }
    None
}

#[derive(Default)]
struct Scan {
    files: u64,
    bytes: u64,
    program: bool,
    /// Пользовательские папки (Plug-ins, Scripts, Presets…) и файлы проектов внутри
    user_content: Vec<PathBuf>,
}

/// Не больше стольких пользовательских путей: перечень показывается человеку.
const USER_CONTENT_LIMIT: usize = 200;

/// Счёт файлов без перехода по ссылкам и точкам соединения.
fn scan(dir: &Path) -> Scan {
    fn walk(dir: &Path, depth: usize, in_user: bool, s: &mut Scan) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let Ok(t) = e.file_type() else { continue };
            if t.is_symlink() {
                continue;
            }
            let name = e.file_name().to_string_lossy().to_lowercase();
            if t.is_dir() {
                let user_dir = !in_user && depth < 3 && USER_CONTENT_DIRS.contains(&name.as_str());
                if user_dir && s.user_content.len() < USER_CONTENT_LIMIT {
                    s.user_content.push(e.path());
                }
                if depth < 64 {
                    walk(&e.path(), depth + 1, in_user || user_dir, s);
                }
            } else {
                s.files += 1;
                s.bytes += e.metadata().map(|m| m.len()).unwrap_or(0);
                let ext = e.path().extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
                if depth <= 6 {
                    s.program |= matches!(ext.as_str(), "exe" | "dll" | "aex" | "8bf" | "plugin" | "ofx" | "vst3");
                }
                if !in_user && USER_CONTENT_EXT.contains(&ext.as_str()) && s.user_content.len() < USER_CONTENT_LIMIT {
                    s.user_content.push(e.path());
                }
            }
        }
    }
    let mut s = Scan::default();
    walk(dir, 0, false, &mut s);
    s
}

// ------------------------------------------------------------------ ярлыки

/// Куда ведёт ярлык .lnk: локальный путь из LinkInfo (формат MS-SHLLINK). Ярлыки на сетевые
/// пути и «виртуальные» объекты оболочки (без LinkInfo) не распознаются — их не трогаем.
pub fn lnk_target(bytes: &[u8]) -> Option<PathBuf> {
    let u32_at = |o: usize| bytes.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let u16_at = |o: usize| bytes.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    if u32_at(0)? != 0x4C {
        return None;
    }
    let flags = u32_at(20)?;
    let mut pos = 0x4C;
    if flags & 0x1 != 0 {
        pos += 2 + u16_at(pos)? as usize;
    }
    if flags & 0x2 == 0 {
        return None;
    }
    let size = u32_at(pos)? as usize;
    let header = u32_at(pos + 4)? as usize;
    let li_flags = u32_at(pos + 8)?;
    let info = bytes.get(pos..pos.checked_add(size)?)?;
    // VolumeIDAndLocalBasePath
    if li_flags & 0x1 == 0 {
        return None;
    }
    let field = |o: usize| u32_at(pos + o).map(|v| v as usize);
    let (base, suffix) = if header >= 0x24 {
        (utf16z(info.get(field(28)?..)?)?, field(32).and_then(|o| info.get(o..)).and_then(utf16z).unwrap_or_default())
    } else {
        (ansi_z(info.get(field(16)?..)?)?, field(24).and_then(|o| info.get(o..)).and_then(ansi_z).unwrap_or_default())
    };
    let full = if suffix.is_empty() {
        base
    } else if base.ends_with('\\') {
        base + &suffix
    } else {
        format!("{base}\\{suffix}")
    };
    let p = PathBuf::from(full);
    plain(&p).then_some(p)
}

fn utf16z(b: &[u8]) -> Option<String> {
    let units: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
    String::from_utf16(&units).ok()
}

/// Строка в кодировке Windows по умолчанию (у русской системы — 1251).
fn ansi_z(b: &[u8]) -> Option<String> {
    let raw: Vec<u8> = b.iter().copied().take_while(|&c| c != 0).collect();
    if raw.is_ascii() {
        return String::from_utf8(raw).ok();
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_ACP};
        let mut out = vec![0u16; raw.len() * 2 + 1];
        // SAFETY: длины буферов переданы точно, out достаточно велик для любой однобайтовой кодировки
        let n = unsafe { MultiByteToWideChar(CP_ACP, 0, raw.as_ptr(), raw.len() as i32, out.as_mut_ptr(), out.len() as i32) };
        (n > 0).then(|| String::from_utf16_lossy(&out[..n as usize]))
    }
    #[cfg(not(windows))]
    None
}

/// Ярлыки (до 4 уровней вложенности), ведущие внутрь `root` или на неё саму.
fn find_shortcuts(root: &Path, dirs: &[PathBuf]) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, root: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let Ok(t) = e.file_type() else { continue };
            let p = e.path();
            if t.is_dir() && !t.is_symlink() {
                if depth < 4 {
                    walk(&p, depth + 1, root, out);
                }
            } else if t.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
                let hit = std::fs::read(&p).ok().and_then(|b| lnk_target(&b)).is_some_and(|t| same(&t, root) || inside(&t, root));
                if hit && !out.iter().any(|o| same(o, &p)) {
                    out.push(p);
                }
            }
        }
    }
    let mut out = vec![];
    for d in dirs {
        walk(d, 0, root, &mut out);
    }
    out
}

// ------------------------------------------------------------------ план

/// Что можно удалить вручную по записи «Установленных приложений». Err — ручное удаление
/// для этой программы не подходит.
pub fn plan(entry: &UninstallEntry, entries: &[UninstallEntry], env: &Env) -> Result<ManualPlan, String> {
    if entry.windows_installer {
        return Err(t(
            "программа установлена через Windows Installer: он ведёт свой учёт, и после ручного удаления она осталась бы в нём. Удалите её в параметрах Windows",
            "the program was installed with Windows Installer: it keeps its own records, and after a manual removal the program would stay in them. Remove it in Windows Settings",
        )
        .into());
    }
    let key = RegistryKey::of(entry);
    if !key.valid() {
        return Err(t("запись программы в реестре названа необычно", "the program's registry entry has an unusual name").into());
    }
    Ok(build_plan(&entry.name, Some(entry), folder_of(entry), entries, env))
}

/// Ручное удаление программы, которая не записала себя в «Установленные приложения»:
/// только по папке, где Editor Helper её нашёл. Без исполняемых файлов в папке или с
/// небезопасной папкой — отказ (запись удалять тоже нечего).
pub fn plan_folder(program: &str, folder: &Path, entries: &[UninstallEntry], env: &Env) -> Result<ManualPlan, String> {
    let plan = build_plan(program, None, Some(folder.to_path_buf()), entries, env);
    if plan.folder.is_none() {
        return Err(plan.folder_note.unwrap_or_else(|| t("папку программы удалить нельзя", "the program folder cannot be removed").into()));
    }
    Ok(plan)
}

fn build_plan(program: &str, entry: Option<&UninstallEntry>, candidate: Option<PathBuf>, entries: &[UninstallEntry], env: &Env) -> ManualPlan {
    let mut user_content = vec![];
    let (folder, folder_note, root) = match &candidate {
        None => (None, Some(t("Программа не указала папку установки — удалится только запись и ничего больше.", "The program did not specify its install folder — only the entry will be removed, nothing else.").to_string()), None),
        Some(c) => match refusal(c, entry, entries, env) {
            Some(why) => (None, Some(tf!("Папка {} не будет удалена: {}.", "The folder {} will not be removed: {}.", c.display(), why)), None),
            None if c.is_dir() => {
                let s = scan(c);
                if s.program {
                    user_content = s.user_content;
                    (Some(FolderInfo { path: c.clone(), files: s.files, bytes: s.bytes }), None, Some(c.clone()))
                } else {
                    (None, Some(tf!("Папка {} не будет удалена: в ней нет файлов программы — похоже, путь в записи неверный.", "The folder {} will not be removed: it has no program files — the path in the entry looks wrong.", c.display())), None)
                }
            }
            None => (None, Some(tf!("Папки {} уже нет на диске.", "The folder {} is no longer on disk.", c.display())), Some(c.clone())),
        },
    };
    let shortcuts = root.as_deref().map(|r| find_shortcuts(r, &env.shortcut_dirs)).unwrap_or_default();
    let product_keys = match (&folder, env.product_keys) {
        (Some(f), Some(find)) => find(&f.path).into_iter().filter(ProductKey::valid).collect(),
        _ => vec![],
    };
    let mut kept: Vec<PathBuf> = vec![];
    let names: Vec<String> = candidate.iter().filter_map(|c| c.file_name().map(|n| n.to_string_lossy().into_owned())).chain([program.to_string()]).collect();
    for base in &env.user_dirs {
        for n in &names {
            let p = base.join(n);
            if !n.trim().is_empty() && !n.contains(['\\', '/']) && p.is_dir() && !kept.iter().any(|k| same(k, &p)) {
                kept.push(p);
            }
        }
    }
    ManualPlan { program: program.to_string(), entry: entry.map(RegistryKey::of), product_keys, folder, folder_note, shortcuts, user_content, kept }
}

fn safe_name(s: &str) -> String {
    let cleaned: String = s.chars().map(|c| if c.is_alphanumeric() || " -_.()".contains(c) { c } else { '_' }).collect();
    let t = cleaned.trim().trim_end_matches('.').chars().take(60).collect::<String>();
    if t.is_empty() {
        "program".into()
    } else {
        t
    }
}

impl ManualPlan {
    /// Задание по выбору пользователя; None — ничего не отмечено.
    pub fn job(&self, sel: Selection, env: &Env) -> Option<Job> {
        let folder = self.folder.as_ref().filter(|_| sel.folder).map(|f| f.path.clone());
        let shortcuts = if sel.shortcuts { self.shortcuts.clone() } else { vec![] };
        let registry = sel.registry && (self.entry.is_some() || !self.product_keys.is_empty());
        if folder.is_none() && !registry && shortcuts.is_empty() {
            return None;
        }
        // Без папки ключи программы не трогаем: они нужны оставшейся установке
        let product_keys = if registry && folder.is_some() { self.product_keys.clone() } else { vec![] };
        let keep_inside = if folder.is_some() && !sel.user_content { self.user_content.clone() } else { vec![] };
        let stamp = chrono::Local::now().format("%Y-%m-%d %H-%M-%S");
        let mut backup = env.backups.join(format!("{stamp} {}", safe_name(&self.program)));
        let mut n = 2;
        while backup.exists() {
            backup = env.backups.join(format!("{stamp} {} ({n})", safe_name(&self.program)));
            n += 1;
        }
        Some(Job {
            program: self.program.clone(),
            entry: self.entry.clone(),
            product_keys,
            folder,
            keep_inside,
            registry,
            shortcuts,
            kept: self.kept.clone(),
            backup,
            english: crate::lang::english(),
        })
    }
}

/// Проверка задания по свежему реестру — и в приложении, и в процессе с правами
/// администратора (он не верит файлу задания на слово).
pub fn validate(job: &Job, entries: &[UninstallEntry], env: &Env) -> Result<(), String> {
    let entry = match &job.entry {
        Some(key) => {
            if !key.valid() {
                return Err(t("неверное имя записи", "invalid entry name").into());
            }
            let e = entries.iter().find(|e| RegistryKey::of(e) == *key).ok_or(t("записи программы в «Установленных приложениях» уже нет", "the program's entry in “Installed apps” is gone"))?;
            if e.windows_installer {
                return Err(t("программа установлена через Windows Installer", "the program was installed with Windows Installer").into());
            }
            Some(e)
        }
        None => None,
    };
    if entry.is_none() && job.folder.is_none() {
        return Err(t("у программы без записи в «Установленных приложениях» удалить можно только её папку", "for a program without an “Installed apps” entry only its folder can be removed").into());
    }
    // С записью папка должна совпасть с ней; без записи проверяется сама папка
    let candidate = match entry {
        Some(e) => folder_of(e),
        None => job.folder.clone(),
    };
    if let Some(f) = &job.folder {
        let c = candidate.as_ref().ok_or(t("в записи программы нет папки установки", "the program's entry has no install folder"))?;
        if !same(f, c) {
            return Err(t("папка не совпадает с записью программы", "the folder does not match the program's entry").into());
        }
        if let Some(why) = refusal(f, entry, entries, env) {
            return Err(tf!("папку удалять нельзя: {}", "the folder must not be removed: {}", why));
        }
        if !scan(f).program {
            return Err(t("в папке нет файлов программы", "the folder has no program files").into());
        }
        for k in &job.keep_inside {
            if !plain(k) || !inside(k, f) {
                return Err(tf!("оставляемый файл вне папки программы: {}", "a file to keep is outside the program folder: {}", k.display()));
            }
        }
        if job.registry && !job.product_keys.is_empty() {
            let fresh = env.product_keys.map(|find| find(f));
            for k in &job.product_keys {
                if !k.valid() || fresh.as_ref().is_some_and(|fresh| !fresh.contains(k)) {
                    return Err(tf!("ключ реестра не относится к этой папке: {}", "the registry key does not belong to this folder: {}", k.display()));
                }
            }
        }
    } else if !job.keep_inside.is_empty() || !job.product_keys.is_empty() {
        return Err(t("без удаления папки ключи программы и её файлы не трогаются", "without removing the folder, the program's keys and files are not touched").into());
    }
    for s in &job.shortcuts {
        let lnk = plain(s) && s.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) && env.shortcut_dirs.iter().any(|d| inside(s, d));
        if !lnk {
            return Err(tf!("ярлык вне рабочего стола и меню «Пуск»: {}", "shortcut outside the desktop and Start menu: {}", s.display()));
        }
        let root = candidate.as_ref().ok_or(t("у программы нет папки, на которую вели бы ярлыки", "the program has no folder the shortcuts could point to"))?;
        if refusal(root, entry, entries, env).is_some() {
            return Err(t("ярлыки ведут в папку, которую удалять нельзя", "the shortcuts point to a folder that must not be removed").into());
        }
        let target = std::fs::read(s).ok().and_then(|b| lnk_target(&b));
        if !target.is_some_and(|t| same(&t, root) || inside(&t, root)) {
            return Err(tf!("ярлык ведёт не в папку программы: {}", "the shortcut does not point to the program folder: {}", s.display()));
        }
    }
    let parent_ok = job.backup.parent().is_some_and(|p| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Backups")));
    if !plain(&job.backup) || !parent_ok {
        return Err(t("неверная папка резервной копии", "invalid backup folder").into());
    }
    if job.folder.as_ref().is_some_and(|f| same(&job.backup, f) || inside(&job.backup, f)) {
        return Err(t("резервная копия не может лежать в удаляемой папке", "the backup cannot be inside the folder being removed").into());
    }
    if job.backup.exists() && std::fs::read_dir(&job.backup).map(|mut d| d.next().is_some()).unwrap_or(true) {
        return Err(t("папка резервной копии уже занята", "the backup folder is already in use").into());
    }
    if job.folder.is_none() && !job.registry && job.shortcuts.is_empty() {
        return Err(t("ничего не выбрано", "nothing is selected").into());
    }
    Ok(())
}

// ------------------------------------------------------------------ удаление

fn io_text(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(5) => t("нет доступа — файлы заняты другой программой или нужны права администратора", "access denied — the files are in use by another program or administrator rights are needed").into(),
        Some(32) | Some(33) => t("файлы заняты другой программой", "the files are in use by another program").into(),
        _ => e.to_string(),
    }
}

/// Файл занят (после перезагрузки его можно будет убрать).
fn in_use(e: &std::io::Error) -> bool {
    matches!(e.raw_os_error(), Some(5) | Some(32) | Some(33))
}

/// Перенос одного элемента: переименованием, а на другой диск — копией и удалением.
fn move_item(src: &Path, dst: &Path) -> std::io::Result<()> {
    match std::fs::rename(src, dst) {
        Ok(()) => Ok(()),
        // ERROR_NOT_SAME_DEVICE
        Err(e) if e.raw_os_error() == Some(17) => {
            if src.is_dir() {
                let mut links = 0;
                copy_tree(src, dst, &mut links)?;
                std::fs::remove_dir_all(src)
            } else {
                std::fs::copy(src, dst)?;
                std::fs::remove_file(src)
            }
        }
        Err(e) => Err(e),
    }
}

/// Папка в резервную копию, кроме `keep` (они остаются на прежнем месте). Переносится
/// целиком всё, что не содержит оставляемого; папки с оставляемым внутри — по частям.
/// Ошибки собираются, перенос остального продолжается.
fn move_except(src: &Path, dst: &Path, keep: &[PathBuf], failed: &mut Vec<(PathBuf, std::io::Error)>) {
    if let Err(e) = std::fs::create_dir_all(dst) {
        failed.push((src.to_path_buf(), e));
        return;
    }
    let children = match std::fs::read_dir(src) {
        Ok(rd) => rd.flatten().collect::<Vec<_>>(),
        Err(e) => {
            failed.push((src.to_path_buf(), e));
            return;
        }
    };
    for c in children {
        let path = c.path();
        if keep.iter().any(|k| same(k, &path)) {
            continue;
        }
        let to = dst.join(c.file_name());
        let is_real_dir = c.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink());
        if is_real_dir && keep.iter().any(|k| inside(k, &path)) {
            move_except(&path, &to, keep, failed);
        } else if let Err(e) = move_item(&path, &to) {
            failed.push((path, e));
        }
    }
}

fn copy_tree(src: &Path, dst: &Path, skipped_links: &mut u64) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let t = e.file_type()?;
        let to = dst.join(e.file_name());
        if t.is_symlink() {
            *skipped_links += 1;
        } else if t.is_dir() {
            copy_tree(&e.path(), &to, skipped_links)?;
        } else {
            std::fs::copy(e.path(), &to)?;
        }
    }
    Ok(())
}

/// Папка целиком в резервную копию: на том же диске — переименованием (мгновенно и
/// целиком или никак), на другом — копированием и удалением оригинала. Ошибка: текст и
/// признак «файлы заняты».
fn move_to_backup(src: &Path, files: &Path) -> Result<(), (String, bool)> {
    std::fs::create_dir_all(files).map_err(|e| (tf!("не создать резервную копию: {}", "could not create the backup: {}", io_text(&e)), false))?;
    let dst = files.join(src.file_name().unwrap_or_default());
    match std::fs::rename(src, &dst) {
        Ok(()) => Ok(()),
        // ERROR_NOT_SAME_DEVICE
        Err(e) if e.raw_os_error() == Some(17) => {
            let mut links = 0;
            copy_tree(src, &dst, &mut links).map_err(|e| (tf!("не удалось скопировать в резервную копию: {} — папка не тронута", "could not copy to the backup: {} — the folder was not touched", io_text(&e)), false))?;
            std::fs::remove_dir_all(src).map_err(|e| (tf!("копия сделана, но часть файлов не удалилась: {}", "the copy was made, but some files were not removed: {}", io_text(&e)), in_use(&e)))
        }
        Err(e) => Err((io_text(&e), in_use(&e))),
    }
}

/// Пустые папки меню «Пуск» после ярлыков (сами корневые папки остаются).
fn prune_shortcut_dir(lnk: &Path, roots: &[PathBuf]) {
    let mut dir = lnk.parent().map(Path::to_path_buf);
    while let Some(d) = dir {
        if !roots.iter().any(|r| inside(&d, r)) || std::fs::remove_dir(&d).is_err() {
            break;
        }
        dir = d.parent().map(Path::to_path_buf);
    }
}

/// Пустые папки резервной копии (если удалить ничего не вышло, копия не нужна).
fn prune_empty(dir: &Path) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                prune_empty(&e.path());
            }
        }
    }
    let _ = std::fs::remove_dir(dir);
}

/// Выполнить проверенное задание. Порядок: папка → ярлыки → запись. Не удалось убрать
/// папку — остальное не трогается: программа не должна пропасть из списка, оставшись на диске.
pub fn execute(job: &Job, env: &Env, running: &[PathBuf]) -> Report {
    let mut r = Report { kept: job.kept.iter().map(|k| k.display().to_string()).collect(), ..Default::default() };
    if let Err(e) = std::fs::create_dir_all(&job.backup) {
        r.failed.push(tf!("Резервная копия: {} — ничего не удалено", "Backup: {} — nothing was removed", io_text(&e)));
        return r;
    }
    let mut folder_ok = true;
    if let Some(f) = &job.folder {
        if let Some(p) = running.iter().find(|p| inside(p, f)) {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            r.failed.push(tf!("Папка {}: работает «{}». Закройте программу и повторите", "Folder {}: “{}” is running. Close the program and try again", f.display(), name));
            folder_ok = false;
        } else if job.keep_inside.is_empty() {
            match move_to_backup(f, &job.backup.join("files")) {
                Ok(()) => r.removed.push(tf!("Папка {}", "Folder {}", f.display())),
                Err((m, busy)) => {
                    r.failed.push(tf!("Папка {}: {}", "Folder {}: {}", f.display(), m));
                    r.reboot |= busy;
                    folder_ok = false;
                }
            }
        } else {
            let mut failed = vec![];
            move_except(f, &job.backup.join("files").join(f.file_name().unwrap_or_default()), &job.keep_inside, &mut failed);
            if failed.is_empty() {
                r.removed.push(tf!("Папка {} (кроме пользовательских файлов)", "Folder {} (except user files)", f.display()));
            } else {
                r.reboot |= failed.iter().any(|(_, e)| in_use(e));
                let (path, e) = &failed[0];
                let more = if failed.len() > 1 { tf!(" и ещё {}", " and {} more", failed.len() - 1) } else { String::new() };
                r.failed.push(tf!("Папка {}: не перенесено {}{more} — {}", "Folder {}: not moved {}{more} — {}", f.display(), path.display(), io_text(e)));
                folder_ok = false;
            }
            for k in &job.keep_inside {
                r.kept.push(tf!("{} (в папке программы)", "{} (in the program folder)", k.display()));
            }
        }
    }
    if !folder_ok {
        if !job.shortcuts.is_empty() {
            r.skipped.push(t("Ярлыки: папка программы не удалена", "Shortcuts: the program folder was not removed").into());
        }
        if job.registry && job.entry.is_some() {
            r.skipped.push(t("Запись в «Установленных приложениях»: папка программы не удалена", "Entry in “Installed apps”: the program folder was not removed").into());
        }
        if job.registry && !job.product_keys.is_empty() {
            r.skipped.push(t("Ключи реестра программы: папка программы не удалена", "The program's registry keys: the program folder was not removed").into());
        }
    } else {
        for (i, s) in job.shortcuts.iter().enumerate() {
            let name = s.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let copy = job.backup.join("shortcuts").join(format!("{i}-{name}"));
            let done = std::fs::create_dir_all(copy.parent().unwrap_or(&job.backup)).and_then(|_| std::fs::copy(s, &copy)).and_then(|_| std::fs::remove_file(s));
            match done {
                Ok(()) => {
                    r.removed.push(tf!("Ярлык {}", "Shortcut {}", s.display()));
                    prune_shortcut_dir(s, &env.shortcut_dirs);
                }
                Err(e) => r.failed.push(tf!("Ярлык {}: {}", "Shortcut {}: {}", s.display(), io_text(&e))),
            }
        }
        if let (true, Some(entry)) = (job.registry, &job.entry) {
            match reg::export(&entry.reg_path(), entry.machine, entry.view32, &job.backup.join("registry.reg")) {
                Err(m) => r.failed.push(tf!("Запись {}: не удалось сохранить её копию ({}) — запись не удалена", "Entry {}: could not back it up ({}) — the entry was not removed", entry.display(), m)),
                Ok(()) => match reg::delete(entry) {
                    Ok(true) => r.removed.push(tf!("Запись «{}» в «Установленных приложениях»", "Entry “{}” in “Installed apps”", job.program)),
                    Ok(false) => r.skipped.push(t("Записи в «Установленных приложениях» уже нет", "The entry in “Installed apps” is already gone").into()),
                    Err(m) => r.failed.push(tf!("Запись {}: {}", "Entry {}: {}", entry.display(), m)),
                },
            }
        }
        if job.registry {
            for (i, key) in job.product_keys.iter().enumerate() {
                let file = job.backup.join(format!("program-key-{i}.reg"));
                match reg::export(&key.display(), true, false, &file) {
                    Err(m) => r.failed.push(tf!("Ключ {}: не удалось сохранить копию ({}) — ключ не удалён", "Key {}: could not back it up ({}) — the key was not removed", key.display(), m)),
                    Ok(()) => match reg::delete_product_key(key) {
                        Ok(true) => r.removed.push(tf!("Ключ реестра {}", "Registry key {}", key.display())),
                        Ok(false) => r.skipped.push(tf!("Ключа {} уже нет", "The key {} is already gone", key.display())),
                        Err(m) => r.failed.push(tf!("Ключ {}: {}", "Key {}: {}", key.display(), m)),
                    },
                }
            }
        }
    }
    if r.removed.is_empty() {
        prune_empty(&job.backup);
    } else {
        let _ = std::fs::write(job.backup.join("README.txt"), readme(job, &r));
    }
    r.backup = job.backup.is_dir().then(|| job.backup.clone());
    r
}

fn readme(job: &Job, r: &Report) -> String {
    let mut s = tf!("Editor Helper: резервная копия перед ручным удалением «{}».\r\n\r\n", "Editor Helper: backup made before manually removing “{}”.\r\n\r\n", job.program);
    s += &r.text().replace('\n', "\r\n");
    if !crate::lang::english() {
        s += "\r\n\r\nКак вернуть: перенесите содержимое files обратно на прежнее место, ярлыки из shortcuts — туда, где они были,\r\nи дважды щёлкните файлы .reg, чтобы вернуть записи реестра.\r\n";
    }
    s += "\r\nEditor Helper backup made before a manual uninstall. To restore: move the contents of files back to their\r\noriginal place, put the shortcuts back and double-click the .reg files.\r\n";
    s
}

#[cfg(windows)]
mod reg {
    use super::{inside, same, ProductKey, RegistryKey, ADOBE_PRODUCT_KEYS, UNINSTALL};
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};

    /// Копия ключа в .reg (путь вида `HKLM\…`; раздел 32/64 — для HKLM).
    pub fn export(path: &str, machine: bool, view32: bool, file: &Path) -> Result<(), String> {
        let exe = std::path::PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into())).join("System32").join("reg.exe");
        let mut cmd = std::process::Command::new(exe);
        cmd.arg("export").arg(path).arg(file).arg("/y");
        if machine {
            cmd.arg(if view32 { "/reg:32" } else { "/reg:64" });
        }
        // CREATE_NO_WINDOW
        let out = cmd.creation_flags(0x0800_0000).output().map_err(|e| e.to_string())?;
        if out.status.success() && file.is_file() {
            Ok(())
        } else {
            Err(crate::tf!("reg.exe завершился с кодом {}", "reg.exe exited with code {}", out.status.code().unwrap_or(-1)))
        }
    }

    fn open(key: &RegistryKey) -> std::io::Result<winreg::RegKey> {
        use winreg::enums::*;
        let hive = winreg::RegKey::predef(if key.machine { HKEY_LOCAL_MACHINE } else { HKEY_CURRENT_USER });
        let view = if key.view32 { KEY_WOW64_32KEY } else { KEY_WOW64_64KEY };
        hive.open_subkey_with_flags(UNINSTALL, KEY_ALL_ACCESS | view)
    }

    /// true — удалена, false — её уже не было.
    pub fn delete(key: &RegistryKey) -> Result<bool, String> {
        let parent = open(key).map_err(|e| e.to_string())?;
        if parent.open_subkey(&key.name).is_err() {
            return Ok(false);
        }
        parent.delete_subkey_all(&key.name).map(|_| true).map_err(|e| match e.raw_os_error() {
            Some(5) => crate::lang::t("нет прав на удаление записи", "no rights to delete the entry").to_string(),
            _ => e.to_string(),
        })
    }

    /// Ключи `HKLM\SOFTWARE\Adobe\<программа>\<версия>`, чей InstallPath лежит в `folder`.
    pub fn product_keys(folder: &Path) -> Vec<ProductKey> {
        use winreg::enums::*;
        let hklm = winreg::RegKey::predef(HKEY_LOCAL_MACHINE);
        let mut out = vec![];
        for app in ADOBE_PRODUCT_KEYS {
            let base = format!(r"SOFTWARE\Adobe\{app}");
            let Ok(k) = hklm.open_subkey_with_flags(&base, KEY_READ | KEY_WOW64_64KEY) else { continue };
            for version in k.enum_keys().flatten() {
                let Ok(v) = k.open_subkey_with_flags(&version, KEY_READ | KEY_WOW64_64KEY) else { continue };
                let Ok(install) = v.get_value::<String, _>("InstallPath") else { continue };
                let p = PathBuf::from(install.trim());
                if p.is_absolute() && (same(&p, folder) || inside(&p, folder)) {
                    out.push(ProductKey { path: format!(r"{base}\{version}") });
                }
            }
        }
        out
    }

    pub fn delete_product_key(key: &ProductKey) -> Result<bool, String> {
        use winreg::enums::*;
        let (parent_path, name) = key.path.rsplit_once('\\').ok_or("неверный ключ")?;
        let hklm = winreg::RegKey::predef(HKEY_LOCAL_MACHINE);
        let parent = hklm.open_subkey_with_flags(parent_path, KEY_ALL_ACCESS | KEY_WOW64_64KEY).map_err(|e| match e.raw_os_error() {
            Some(5) => crate::lang::t("нет прав на удаление ключа", "no rights to delete the key").to_string(),
            _ => e.to_string(),
        })?;
        if parent.open_subkey(name).is_err() {
            return Ok(false);
        }
        parent.delete_subkey_all(name).map(|_| true).map_err(|e| e.to_string())
    }
}

#[cfg(not(windows))]
mod reg {
    use super::{ProductKey, RegistryKey};
    use std::path::Path;
    pub fn export(_path: &str, _machine: bool, _view32: bool, _file: &Path) -> Result<(), String> {
        Err("только Windows".into())
    }
    pub fn delete(_key: &RegistryKey) -> Result<bool, String> {
        Err("только Windows".into())
    }
    pub fn product_keys(_folder: &Path) -> Vec<ProductKey> {
        vec![]
    }
    pub fn delete_product_key(_key: &ProductKey) -> Result<bool, String> {
        Err("только Windows".into())
    }
}

// ------------------------------------------------------------------ запуск

/// Нужны ли права администратора: запись HKLM, папка или ярлык в защищённом месте.
pub fn needs_admin(job: &Job) -> bool {
    use crate::install::copier::needs_elevation;
    (job.registry && (job.entry.as_ref().is_some_and(|e| e.machine) || !job.product_keys.is_empty()))
        || job.folder.as_ref().and_then(|f| f.parent()).is_some_and(needs_elevation)
        || job.shortcuts.iter().filter_map(|s| s.parent()).any(needs_elevation)
}

fn run_here(job: &Job) -> Result<Report, String> {
    let env = Env::system();
    validate(job, &crate::platform::registry::uninstall_details(), &env)?;
    Ok(execute(job, &env, &crate::platform::process::running_images()))
}

/// Точка входа процесса `--eh-manual-uninstall-worker <job.json>`: отчёт — в .result.
pub fn run_worker(job_path: &Path) -> i32 {
    let outcome = std::fs::read_to_string(job_path).map_err(|e| e.to_string()).and_then(|t| serde_json::from_str::<Job>(&t).map_err(|e| e.to_string())).and_then(|job| {
        crate::lang::set_english(job.english);
        run_here(&job)
    });
    let text = match &outcome {
        Ok(r) => serde_json::to_string(r).unwrap_or_default(),
        Err(m) => serde_json::to_string(&Report { failed: vec![m.clone()], ..Default::default() }).unwrap_or_default(),
    };
    let _ = std::fs::write(job_path.with_extension("result"), text);
    i32::from(outcome.is_err())
}

/// Выполнить задание: здесь же или через UAC, если нужны права администратора.
pub async fn run(job: Job) -> Result<Report, String> {
    if !needs_admin(&job) {
        return tokio::task::spawn_blocking(move || run_here(&job)).await.map_err(|e| e.to_string())?;
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = crate::paths::installs_root().join(".jobs");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let file = dir.join(format!("manual-{}.json", std::process::id()));
    std::fs::write(&file, serde_json::to_string(&job).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let result = file.with_extension("result");
    let _ = std::fs::remove_file(&result);
    let launched = crate::platform::process::start_elevated(&exe, &[WORKER_FLAG, &file.display().to_string()]);
    let launched = match launched {
        Ok(l) => l,
        Err(e) => {
            let _ = std::fs::remove_file(&file);
            return Err(match e {
                crate::platform::process::LaunchError::UacCancelled => {
                    t("права администратора не получены (окно UAC закрыто) — ничего не удалено", "administrator rights were not granted (the UAC window was closed) — nothing was removed").to_string()
                }
                other => other.to_string(),
            });
        }
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30 * 60);
    while launched.exit_code().is_none() && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    let answer = std::fs::read_to_string(&result);
    let _ = std::fs::remove_file(&file);
    let _ = std::fs::remove_file(&result);
    let report: Report = answer.ok().and_then(|t| serde_json::from_str(&t).ok()).ok_or(t("процесс удаления не вернул отчёт", "the removal process did not return a report"))?;
    Ok(report)
}

// ------------------------------------------------------------------ для карточки каталога

/// Ручное удаление версии с карточки: по записи в «Установленных приложениях», а если
/// программа себя не записала — по папке, где её сейчас находит Editor Helper.
pub fn plan_for(ctx: &crate::install::installer::InstallContext, variant: &crate::model::Resource, several: bool) -> Result<ManualPlan, String> {
    let entries = ctx.system.uninstall_details();
    if let Some(entry) = crate::install::uninstaller::find_entry(ctx, variant, several) {
        return plan(&entry, &entries, &Env::system());
    }
    let folder = detected_folder(ctx, variant, several).ok_or(t(
        "программа не найдена ни в «Установленных приложениях» Windows, ни в своей папке",
        "the program was found neither in Windows “Installed apps” nor in its own folder",
    ))?;
    plan_folder(&variant.title, &folder, &entries, &Env::system())
}

/// Папка программы по тому, чем её сейчас подтверждает обнаружение (папка или главный
/// EXE). Название папки должно совпадать с названием программы: иначе это может быть
/// общая папка, где лежит и чужое (например, D:\Tools с portable-программами).
pub fn detected_folder(ctx: &crate::install::installer::InstallContext, variant: &crate::model::Resource, several: bool) -> Option<PathBuf> {
    use crate::install::detector::InstallState;
    let found = ctx.detection.detect(variant, several, ctx.system.as_ref());
    if found.state != InstallState::Installed {
        return None;
    }
    let evidence = PathBuf::from(found.evidence?);
    if !plain(&evidence) {
        return None;
    }
    let folder = if evidence.is_dir() { evidence } else { program_root(&evidence)? };
    names_match(&folder, &variant.title).then_some(folder)
}

/// Корень программы по её EXE: у редакторов Adobe EXE лежит в «Support Files»
/// (Illustrator — глубже, в Support Files\Contents\Windows).
fn program_root(exe: &Path) -> Option<PathBuf> {
    let parent = exe.parent()?;
    let support = parent.ancestors().take(4).find(|a| a.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Support Files")));
    Some(support.and_then(Path::parent).unwrap_or(parent).to_path_buf())
}

/// Папка «Adobe After Effects 2021» — это «Adobe After Effects 2021»: название программы
/// без версии целиком входит в имя папки.
fn names_match(folder: &Path, title: &str) -> bool {
    let Some(name) = folder.file_name().map(|n| n.to_string_lossy().to_lowercase()) else { return false };
    let base = crate::card_versions::base_title(title).trim().to_lowercase();
    base.chars().filter(|c| c.is_alphanumeric()).count() >= 3 && crate::card_versions::contains_whole(&name, &base)
}

/// Выполнить задание и проверить заново, осталась ли программа. (удалена, итог, отчёт)
pub async fn uninstall(
    ctx: &crate::install::installer::InstallContext,
    variant: &crate::model::Resource,
    several: bool,
    job: Job,
    progress: crate::install::installer::Progress,
) -> (bool, String, Report) {
    use crate::install::detector::InstallState;
    use crate::install::installer::{InstallStage, InstallStatus};
    progress(InstallStatus::new(InstallStage::Uninstalling, t("Ручное удаление: перенос в резервную копию", "Manual removal: moving to a backup")));
    let mut report = run(job).await.unwrap_or_else(|m| Report { failed: vec![m], ..Default::default() });
    progress(InstallStatus::new(InstallStage::Checking, t("Проверка удаления", "Verifying removal")));
    let state = {
        let (det, sys, inv, res) = (ctx.detection.clone(), ctx.system.clone(), ctx.invalidate.clone(), variant.clone());
        tokio::task::spawn_blocking(move || {
            inv();
            det.detect(&res, several, sys.as_ref()).state
        })
        .await
        .unwrap_or(InstallState::Installed)
    };
    let gone = state != InstallState::Installed;
    report.still_detected = !gone && !report.removed.is_empty();
    if gone {
        ctx.ledger.remove(&variant.id);
        ctx.detection.forget(&variant.id);
    }
    let removed = gone && report.failed.is_empty() && !report.removed.is_empty();
    let message = if removed {
        t("Удалено вручную", "Removed manually").to_string()
    } else if report.removed.is_empty() {
        let why = report.failed.first().map(String::as_str).unwrap_or(t("ничего не удалено", "nothing was removed"));
        tf!("Ручное удаление не выполнено: {}", "Manual removal failed: {}", why)
    } else if gone {
        t("Удалено не всё — подробности в отчёте", "Not everything was removed — see the report for details").to_string()
    } else {
        t("Часть удалена, но программа по-прежнему обнаруживается — подробности в отчёте", "Part was removed, but the program is still detected — see the report for details").to_string()
    };
    let stage = if removed { InstallStage::Removed } else { InstallStage::Failed };
    progress(InstallStatus { stage, text: message.clone(), percent: removed.then_some(100.0), detail: None });
    eh_shared::diagnostics::info("uninstall.manual", &format!("{}: removed {}, failed {}, skipped {}", variant.title, report.removed.len(), report.failed.len(), report.skipped.len()));
    (removed, message, report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, location: &str) -> UninstallEntry {
        UninstallEntry { name: name.into(), key: format!("{name}-key"), location: Some(location.into()), per_user: true, ..Default::default() }
    }

    fn env() -> Env {
        Env {
            protected: vec![r"C:\Windows".into(), r"C:\Windows\System32".into(), r"C:\Program Files".into(), r"C:\Users\u\AppData\Local".into(), r"C:\Users\u".into(), r"C:\Users".into()],
            own: vec![r"C:\Users\u\AppData\Local\EditorHelper".into()],
            system: vec![r"C:\Windows".into()],
            machine_only: vec![r"C:\Program Files".into()],
            ..Default::default()
        }
    }

    fn refused(folder: &str, e: &UninstallEntry, all: &[UninstallEntry]) -> Option<String> {
        refusal(Path::new(folder), Some(e), all, &env())
    }

    #[test]
    fn unsafe_folders_are_refused() {
        let mut e = entry("Tool", r"C:\Tools\Tool");
        e.per_user = false;
        let all = vec![e.clone()];
        assert_eq!(refused(r"C:\Tools\Tool", &e, &all), None);
        assert!(refused(r"C:\Tool", &e, &all).is_some(), "корень диска");
        assert!(refused(r"C:\Program Files", &e, &all).is_some(), "сама Program Files");
        assert!(refused(r"C:\Users\u", &e, &all).is_some(), "профиль");
        assert!(refused(r"C:\Users", &e, &all).is_some(), "над профилями");
        assert!(refused(r"C:\Windows\System32\Tool", &e, &all).is_some(), "внутри Windows");
        assert!(refused(r"C:\Program Files\Common Files\Tool", &e, &all).is_some());
        assert!(refused(r"C:\Program Files\Adobe", &e, &all).is_some());
        assert!(refused(r"C:\Program Files\Adobe\Adobe Creative Cloud", &e, &all).is_some());
        assert!(refused(r"C:\Program Files (x86)\Common Files\Adobe\CEP", &e, &all).is_some());
        assert_eq!(refused(r"C:\Program Files\Adobe\Adobe Bridge 2024", &e, &all), None, "сама программа Adobe — можно");
        assert!(refused(r"C:\Users\u\AppData\Local\EditorHelper\installs", &e, &all).is_some(), "данные Editor Helper");
        assert!(refused(r"C:\Tools\..\Windows", &e, &all).is_some(), "..");
        assert!(refused(r"Tools\Tool", &e, &all).is_some(), "относительный путь");
    }

    #[test]
    fn folder_with_another_program_is_refused() {
        let e = entry("Suite", r"D:\Apps\Suite");
        let other = UninstallEntry { name: "Suite Helper".into(), key: "h".into(), icon_exe: Some(r"D:\Apps\Suite\helper\helper.exe".into()), ..Default::default() };
        let twin = UninstallEntry { name: "Suite".into(), key: "Suite-32".into(), location: Some(r"D:\Apps\Suite".into()), ..Default::default() };
        assert!(refused(r"D:\Apps\Suite", &e, &[e.clone(), other.clone()]).unwrap().contains("Suite Helper"));
        assert_eq!(refused(r"D:\Apps\Suite", &e, &[e.clone(), twin]), None, "та же программа в другом разделе реестра");
        let outside = UninstallEntry { name: "Other".into(), key: "o".into(), location: Some(r"D:\Apps\Other".into()), ..Default::default() };
        assert_eq!(refused(r"D:\Apps\Suite", &e, &[outside]), None);
    }

    #[test]
    fn creative_cloud_and_msi_programs_are_not_removed_by_hand() {
        let mut ae = entry("Adobe After Effects 2024", r"D:\Adobe\Adobe After Effects 2024");
        ae.uninstall_string = Some(r#""C:\Program Files (x86)\Common Files\Adobe\Adobe Desktop Common\HDBox\Uninstaller.exe" --uninstall=1"#.into());
        assert!(refused(r"D:\Adobe\Adobe After Effects 2024", &ae, &[]).unwrap().contains("Creative Cloud"));
        let msi = UninstallEntry { windows_installer: true, ..entry("Msi", r"D:\Apps\Msi") };
        assert!(plan(&msi, &[], &env()).unwrap_err().contains("Windows Installer"));
    }

    #[test]
    fn user_entry_cannot_point_into_protected_folders() {
        let e = entry("Sneaky", r"C:\Program Files\Victim");
        assert!(refused(r"C:\Program Files\Victim", &e, &[]).unwrap().contains("защищённую"));
        let machine = UninstallEntry { per_user: false, ..e.clone() };
        assert_eq!(refused(r"C:\Program Files\Victim", &machine, &[]), None);
    }

    #[test]
    fn folder_from_uninstaller_only_when_signals_agree() {
        let mut e = UninstallEntry { name: "A".into(), key: "A".into(), ..Default::default() };
        e.uninstall_string = Some(r#""D:\Apps\A\unins000.exe" /SILENT"#.into());
        assert_eq!(folder_of(&e), None, "одного деинсталлятора мало");
        e.icon_exe = Some(r"D:\Apps\A\a.exe".into());
        assert_eq!(folder_of(&e), Some(PathBuf::from(r"D:\Apps\A")));
        e.icon_exe = Some(r"D:\Other\a.exe".into());
        assert_eq!(folder_of(&e), None);
        e.location = Some(r"D:\Apps\A".into());
        assert_eq!(folder_of(&e), Some(PathBuf::from(r"D:\Apps\A")));
    }

    /// Ярлык в формате MS-SHLLINK: без IDList, LinkInfo с ANSI и (по желанию) Unicode-путём.
    pub(super) fn fake_lnk(target: &str, unicode: bool) -> Vec<u8> {
        let mut b = vec![0u8; 0x4C];
        b[0] = 0x4C;
        b[20..24].copy_from_slice(&0x2u32.to_le_bytes());
        let header: u32 = if unicode { 0x24 } else { 0x1C };
        let ansi: Vec<u8> = target.bytes().filter(u8::is_ascii).chain([0]).collect();
        let wide: Vec<u8> = target.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        let base_off = header;
        let suffix_off = base_off + ansi.len() as u32;
        let wide_off = suffix_off + 1;
        let wide_suffix = wide_off + wide.len() as u32;
        let mut info = vec![];
        let size = if unicode { wide_suffix + 2 } else { suffix_off + 1 };
        for v in [size, header, 1, 0, base_off, 0, suffix_off] {
            info.extend(v.to_le_bytes());
        }
        if unicode {
            info.extend(wide_off.to_le_bytes());
            info.extend(wide_suffix.to_le_bytes());
        }
        info.extend(&ansi);
        info.push(0);
        if unicode {
            info.extend(&wide);
            info.extend([0, 0]);
        }
        b.extend(info);
        b
    }

    #[test]
    fn reads_shortcut_targets() {
        assert_eq!(lnk_target(&fake_lnk(r"D:\Apps\Tool\tool.exe", false)), Some(PathBuf::from(r"D:\Apps\Tool\tool.exe")));
        assert_eq!(lnk_target(&fake_lnk(r"D:\Программы\Тул\tool.exe", true)), Some(PathBuf::from(r"D:\Программы\Тул\tool.exe")));
        assert_eq!(lnk_target(b"not a shortcut"), None);
        assert_eq!(lnk_target(&fake_lnk(r"relative\tool.exe", false)), None);
        let mut cut = fake_lnk(r"D:\Apps\Tool\tool.exe", false);
        cut.truncate(0x50);
        assert_eq!(lnk_target(&cut), None, "обрезанный файл");
    }

    #[test]
    fn report_lists_everything() {
        let r = Report {
            removed: vec!["Папка D:\\A".into()],
            failed: vec!["Ярлык X: занят".into()],
            skipped: vec![],
            kept: vec!["C:\\Users\\u\\AppData\\Roaming\\A".into()],
            backup: Some(r"C:\B\1".into()),
            reboot: true,
            still_detected: false,
        };
        let t = r.text();
        assert!(t.contains("Удалено:\n• Папка D:\\A") && t.contains("Не удалось:") && t.contains("остались на месте") && t.contains(r"C:\B\1"), "{t}");
        assert!(!t.contains("Не тронуто"));
        assert!(t.contains("Перезагрузите компьютер"), "{t}");
        assert!(!r.ok());
        let calm = Report { removed: vec!["Папка D:\\A".into()], ..Default::default() };
        assert!(calm.text().contains("Перезагрузка не требуется"));
    }

    #[test]
    fn adobe_product_keys_only() {
        for good in [r"SOFTWARE\Adobe\After Effects\18.0", r"SOFTWARE\Adobe\Photoshop\150.0"] {
            assert!(ProductKey { path: good.into() }.valid(), "{good}");
        }
        for bad in [r"SOFTWARE\Adobe\After Effects", r"SOFTWARE\Microsoft\Windows\CurrentVersion", r"SOFTWARE\Adobe\After Effects\..\x", r"SOFTWARE\Adobe\Unknown\1.0", r"SOFTWARE\Adobe\After Effects\18.0\sub"] {
            assert!(!ProductKey { path: bad.into() }.valid(), "{bad}");
        }
    }

    #[test]
    fn program_root_from_exe() {
        assert_eq!(program_root(Path::new(r"C:\PF\Adobe\Adobe After Effects 2021\Support Files\AfterFX.exe")), Some(PathBuf::from(r"C:\PF\Adobe\Adobe After Effects 2021")));
        assert_eq!(
            program_root(Path::new(r"C:\PF\Adobe\Adobe Illustrator 2024\Support Files\Contents\Windows\Illustrator.exe")),
            Some(PathBuf::from(r"C:\PF\Adobe\Adobe Illustrator 2024"))
        );
        assert_eq!(program_root(Path::new(r"D:\Apps\Tool\tool.exe")), Some(PathBuf::from(r"D:\Apps\Tool")));
        assert!(names_match(Path::new(r"C:\PF\Adobe\Adobe After Effects 2021"), "Adobe After Effects 2021"));
        assert!(!names_match(Path::new(r"D:\Tools"), "HandBrake 1.9"), "общая папка с другим именем");
    }
}
