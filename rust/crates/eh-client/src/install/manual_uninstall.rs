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
//! Отмеченное удаляется сразу, без резервных и временных копий (решение владельца,
//! 05.12.2026). Перед удалением папка проверяется на занятые файлы: если программа или её
//! файлы заняты, не удаляется ничего. Настройки и проекты пользователя (AppData,
//! «Документы») не трогаются — найденные папки перечисляются в отчёте. Службы, драйверы и общие библиотеки ручное удаление не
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
    /// Настройки, кэш и файлы пользователя этой версии вне папки программы: удаляются
    /// только по отдельной галочке (полное удаление)
    pub related: Vec<super::related_data::Item>,
    /// Название, по которому искались данные версии (название карточки)
    pub title: String,
}

/// Пункты, которые пользователь оставил отмеченными.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub folder: bool,
    pub registry: bool,
    pub shortcuts: bool,
    /// Удалить и пользовательские файлы внутри папки программы
    pub user_content: bool,
    /// Полное удаление: настройки и кэш этой версии вне папки программы
    pub settings: bool,
    /// Полное удаление: пресеты и другие файлы пользователя этой версии
    pub user_files: bool,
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
    /// Данные версии вне папки программы, отмеченные для удаления. Удаляет их само
    /// приложение (от имени пользователя), а не процесс с правами администратора
    #[serde(default)]
    pub related: Vec<super::related_data::Item>,
    /// Название карточки: по нему перечень данных версии сверяется перед удалением
    #[serde(default)]
    pub title: String,
    /// Язык отчёта: процесс с правами администратора не знает настроек приложения
    #[serde(default)]
    pub english: bool,
}

/// Итог: что удалено, что нет и почему, что оставлено.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub removed: Vec<String>,
    pub failed: Vec<String>,
    pub skipped: Vec<String>,
    pub kept: Vec<String>,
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
    ManualPlan { program: program.to_string(), entry: entry.map(RegistryKey::of), product_keys, folder, folder_note, shortcuts, user_content, kept, related: vec![], title: program.to_string() }
}

impl ManualPlan {
    /// Задание по выбору пользователя; None — ничего не отмечено.
    pub fn job(&self, sel: Selection) -> Option<Job> {
        let folder = self.folder.as_ref().filter(|_| sel.folder).map(|f| f.path.clone());
        let shortcuts = if sel.shortcuts { self.shortcuts.clone() } else { vec![] };
        let registry = sel.registry && (self.entry.is_some() || !self.product_keys.is_empty());
        if folder.is_none() && !registry && shortcuts.is_empty() {
            return None;
        }
        // Без папки ключи программы не трогаем: они нужны оставшейся установке
        let product_keys = if registry && folder.is_some() { self.product_keys.clone() } else { vec![] };
        let keep_inside = if folder.is_some() && !sel.user_content { self.user_content.clone() } else { vec![] };
        use super::related_data::Kind;
        let related = self.related.iter().filter(|i| (i.kind == Kind::Settings && sel.settings) || (i.kind == Kind::UserFiles && sel.user_files)).cloned().collect();
        Some(Job {
            program: self.program.clone(),
            entry: self.entry.clone(),
            product_keys,
            folder,
            keep_inside,
            registry,
            shortcuts,
            kept: self.kept.clone(),
            related,
            title: self.title.clone(),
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

/// Занята ли папка: Windows не переименует папку, пока открыт хоть один файл внутри.
/// Папка переименовывается рядом и сразу возвращается — до удаления, чтобы занятая
/// программа не осталась удалённой наполовину. None — можно удалять.
fn busy_error(folder: &Path) -> Option<std::io::Error> {
    let name = folder.file_name()?.to_string_lossy().into_owned();
    let probe = folder.with_file_name(format!("{name}.eh-check-{}", std::process::id()));
    if probe.exists() {
        return None;
    }
    match std::fs::rename(folder, &probe) {
        Ok(()) => {
            // вернуть на место; не вышло сразу — несколько попыток
            for _ in 0..20 {
                if std::fs::rename(&probe, folder).is_ok() {
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Some(std::io::Error::other(tf!("папка временно переименована в {} и не вернулась на место", "the folder was renamed to {} and could not be moved back", probe.display())))
        }
        Err(e) if in_use(&e) => Some(e),
        // другие ошибки скажет само удаление
        Err(_) => None,
    }
}

/// Удаление файла или пустой папки; атрибут «только чтение» снимается.
fn remove_force(p: &Path, dir: bool) -> std::io::Result<()> {
    let remove = |p: &Path| if dir { std::fs::remove_dir(p) } else { std::fs::remove_file(p) };
    match remove(p) {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            let mut perms = std::fs::symlink_metadata(p)?.permissions();
            if !perms.readonly() {
                return Err(e);
            }
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            std::fs::set_permissions(p, perms)?;
            remove(p)
        }
        other => other,
    }
}

/// Ссылка (символическая или точка соединения) на папку: удаляется сама ссылка.
fn is_dir_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_type().is_symlink() && meta.file_attributes() & 0x10 != 0
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

/// Удаление насовсем. Ссылки не раскрываются: убирается только сама ссылка, а не то, куда
/// она ведёт. Ошибки собираются, удаление остального продолжается.
pub(super) fn delete_tree(p: &Path, failed: &mut Vec<(PathBuf, std::io::Error)>) {
    let meta = match std::fs::symlink_metadata(p) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => return failed.push((p.to_path_buf(), e)),
    };
    let done = if meta.file_type().is_symlink() {
        remove_force(p, is_dir_link(&meta))
    } else if meta.is_dir() {
        match std::fs::read_dir(p) {
            Ok(rd) => {
                for c in rd {
                    match c {
                        Ok(c) => delete_tree(&c.path(), failed),
                        Err(e) => failed.push((p.to_path_buf(), e)),
                    }
                }
            }
            Err(e) => return failed.push((p.to_path_buf(), e)),
        }
        remove_force(p, true)
    } else {
        remove_force(p, false)
    };
    if let Err(e) = done {
        // папка не пуста из-за уже записанной ошибки внутри — повторять её не нужно
        let inner = meta.is_dir() && failed.iter().any(|(f, _)| inside(f, p));
        if !inner {
            failed.push((p.to_path_buf(), e));
        }
    }
}

/// Папка без `keep` (они остаются на прежнем месте): всё, что не содержит оставляемого,
/// удаляется целиком, папки с оставляемым внутри — по частям.
fn delete_except(src: &Path, keep: &[PathBuf], failed: &mut Vec<(PathBuf, std::io::Error)>) {
    let children = match std::fs::read_dir(src) {
        Ok(rd) => rd.flatten().collect::<Vec<_>>(),
        Err(e) => return failed.push((src.to_path_buf(), e)),
    };
    for c in children {
        let path = c.path();
        if keep.iter().any(|k| same(k, &path)) {
            continue;
        }
        let is_real_dir = c.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink());
        if is_real_dir && keep.iter().any(|k| inside(k, &path)) {
            delete_except(&path, keep, failed);
        } else {
            delete_tree(&path, failed);
        }
    }
}

/// Итог удаления папки: всё ли удалено и что помешало.
fn folder_result(r: &mut Report, f: &Path, failed: &[(PathBuf, std::io::Error)], whole: String) -> bool {
    if failed.is_empty() {
        r.removed.push(whole);
        return true;
    }
    r.reboot |= failed.iter().any(|(_, e)| in_use(e));
    let (path, e) = &failed[0];
    let more = if failed.len() > 1 { tf!(" и ещё {}", " and {} more", failed.len() - 1) } else { String::new() };
    r.failed.push(tf!("Папка {}: не удалено {}{more} — {}", "Folder {}: not removed {}{more} — {}", f.display(), path.display(), io_text(e)));
    false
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

/// Выполнить проверенное задание. Порядок: папка → ярлыки → запись. Не удалось убрать
/// папку — остальное не трогается: программа не должна пропасть из списка, оставшись на диске.
pub fn execute(job: &Job, env: &Env, running: &[PathBuf]) -> Report {
    let mut r = Report { kept: job.kept.iter().map(|k| k.display().to_string()).collect(), ..Default::default() };
    let mut folder_ok = true;
    if let Some(f) = &job.folder {
        if let Some(p) = running.iter().find(|p| inside(p, f)) {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            r.failed.push(tf!("Папка {}: работает «{}». Закройте программу и повторите", "Folder {}: “{}” is running. Close the program and try again", f.display(), name));
            folder_ok = false;
        } else if let Some(e) = busy_error(f) {
            r.failed.push(tf!("Папка {}: {} — ничего не удалено", "Folder {}: {} — nothing was removed", f.display(), io_text(&e)));
            r.reboot |= in_use(&e);
            folder_ok = false;
        } else if job.keep_inside.is_empty() {
            let mut failed = vec![];
            delete_tree(f, &mut failed);
            folder_ok = folder_result(&mut r, f, &failed, tf!("Папка {}", "Folder {}", f.display()));
        } else {
            let mut failed = vec![];
            delete_except(f, &job.keep_inside, &mut failed);
            folder_ok = folder_result(&mut r, f, &failed, tf!("Папка {} (кроме пользовательских файлов)", "Folder {} (except user files)", f.display()));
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
        return r;
    }
    for s in &job.shortcuts {
        match remove_force(s, false) {
            Ok(()) => {
                r.removed.push(tf!("Ярлык {}", "Shortcut {}", s.display()));
                prune_shortcut_dir(s, &env.shortcut_dirs);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => r.skipped.push(tf!("Ярлыка {} уже нет", "The shortcut {} is already gone", s.display())),
            Err(e) => r.failed.push(tf!("Ярлык {}: {}", "Shortcut {}: {}", s.display(), io_text(&e))),
        }
    }
    if let (true, Some(entry)) = (job.registry, &job.entry) {
        match reg::delete(entry) {
            Ok(true) => r.removed.push(tf!("Запись «{}» в «Установленных приложениях»", "Entry “{}” in “Installed apps”", job.program)),
            Ok(false) => r.skipped.push(t("Записи в «Установленных приложениях» уже нет", "The entry in “Installed apps” is already gone").into()),
            Err(m) => r.failed.push(tf!("Запись {}: {}", "Entry {}: {}", entry.display(), m)),
        }
    }
    if job.registry {
        for key in &job.product_keys {
            match reg::delete_product_key(key) {
                Ok(true) => r.removed.push(tf!("Ключ реестра {}", "Registry key {}", key.display())),
                Ok(false) => r.skipped.push(tf!("Ключа {} уже нет", "The key {} is already gone", key.display())),
                Err(m) => r.failed.push(tf!("Ключ {}: {}", "Key {}: {}", key.display(), m)),
            }
        }
    }
    r
}

#[cfg(windows)]
mod reg {
    use super::{inside, same, ProductKey, RegistryKey, ADOBE_PRODUCT_KEYS, UNINSTALL};
    use std::path::{Path, PathBuf};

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

/// Выполнить задание и, если программа убрана без ошибок, удалить отмеченные данные
/// версии. Данные лежат в профиле пользователя, поэтому их удаляет само приложение: процесс
/// с правами администратора мог бы работать от имени другой учётной записи.
pub async fn run(job: Job) -> Result<Report, String> {
    run_with(job, super::related_data::Roots::system()).await
}

/// То же с заданными папками данных пользователя (проверки на временном профиле).
pub async fn run_with(job: Job, roots: super::related_data::Roots) -> Result<Report, String> {
    let (related, title, folder) = (job.related.clone(), job.title.clone(), job.folder.clone());
    let mut report = run_program(job).await?;
    if related.is_empty() {
        return Ok(report);
    }
    if !report.failed.is_empty() {
        report.skipped.push(t("Настройки и данные версии не тронуты: программа удалена не полностью", "Version settings and data were left alone: the program was not removed completely").to_string());
        return Ok(report);
    }
    let (removed, failed) = tokio::task::spawn_blocking(move || {
        use super::related_data as rd;
        let name = folder.as_ref().and_then(|f| f.file_name()).map(|n| n.to_string_lossy().into_owned());
        // папки программы уже нет: номер версии берётся из года в названии
        let fresh = rd::find(&title, name.as_deref(), None, &roots);
        let fresh = if related.iter().all(|i| fresh.iter().any(|f| f.path == i.path && f.key == i.key)) { fresh } else { related_fallback(&related, &title, name.as_deref(), &roots) };
        rd::delete(&related, &fresh, &roots)
    })
    .await
    .map_err(|e| e.to_string())?;
    report.removed.extend(removed);
    report.failed.extend(failed);
    Ok(report)
}

/// Перечень по номеру версии, с которым строился план (его дал EXE, которого уже нет).
fn related_fallback(related: &[super::related_data::Item], title: &str, name: Option<&str>, roots: &super::related_data::Roots) -> Vec<super::related_data::Item> {
    let major = related.iter().find_map(|i| {
        let last = i.path.as_ref().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).or_else(|| i.key.as_ref().and_then(|k| k.rsplit('\\').next().map(str::to_string)))?;
        last.split_once('.').and_then(|(a, _)| a.parse::<i64>().ok())
    });
    super::related_data::find(title, name, major, roots)
}

async fn run_program(job: Job) -> Result<Report, String> {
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
    let mut found = if let Some(entry) = crate::install::uninstaller::find_entry(ctx, variant, several) {
        plan(&entry, &entries, &Env::system())?
    } else {
        let folder = detected_folder(ctx, variant, several).ok_or(t(
            "программа не найдена ни в «Установленных приложениях» Windows, ни в своей папке",
            "the program was found neither in Windows “Installed apps” nor in its own folder",
        ))?;
        plan_folder(&variant.title, &folder, &entries, &Env::system())?
    };
    // данные версии ищутся по названию карточки: оно же попадёт в задание для сверки
    found.title = variant.title.clone();
    let folder = found.folder.as_ref().map(|f| f.path.clone());
    let name = folder.as_ref().and_then(|f| f.file_name()).map(|n| n.to_string_lossy().into_owned());
    found.related = super::related_data::find(&found.title, name.as_deref(), folder.as_deref().and_then(exe_major), &super::related_data::Roots::system());
    Ok(found)
}

/// Старший номер версии главного EXE редактора Adobe (After Effects 2025 → 25).
fn exe_major(folder: &Path) -> Option<i64> {
    ["Support Files\\AfterFX.exe", "Adobe Premiere Pro.exe", "Adobe Media Encoder.exe"]
        .iter()
        .map(|rel| folder.join(rel))
        .filter(|p| p.is_file())
        .find_map(|p| crate::platform::registry::file_version(&p))
        .and_then(|v| v.split(['.', ' ']).next().and_then(|m| m.parse().ok()))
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
    progress(InstallStatus::new(InstallStage::Uninstalling, t("Ручное удаление: удаление файлов", "Manual removal: deleting files")));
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
