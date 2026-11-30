//! Системные уведомления Windows (toast): появляются поверх рабочего стола, остаются в
//! центре уведомлений и учитывают «Не беспокоить» и отключение уведомлений приложения.
//!
//! Нажатие открывает ссылку `editorhelper:open?…` (активация по протоколу): так оно
//! работает и из центра уведомлений, и когда приложение уже закрыто. Ссылку получает
//! вторая копия программы и передаёт уже запущенной (WM_COPYDATA), а если приложения нет —
//! сама открывает нужный раздел после запуска. Ссылка только открывает раздел: ни
//! установку, ни обновление она не начинает — их запускает пользователь кнопкой.
//!
//! Исключение — кнопки «Установить» и «Позже» в уведомлении о скачанном установщике
//! (`editorhelper:launch?…`). Они только отвечают на уже открытый в приложении вопрос и
//! несут его одноразовый случайный ключ: ссылка с другим ключом (например, со страницы в
//! браузере) ничего не запускает.
//!
//! Регистрация — в HKCU (без прав администратора): AppUserModelId с названием и значком
//! для уведомлений и схема `editorhelper:`. Нет WinRT (старая Windows) или уведомление не
//! принято — вызывающий показывает прежнее уведомление значка в трее.

use std::path::{Path, PathBuf};

/// Идентификатор приложения для уведомлений Windows.
pub const AUMID: &str = "EditorHelper.Desktop";
/// Схема ссылок из уведомлений.
pub const SCHEME: &str = "editorhelper";
/// Аргумент командной строки, с которым Windows запускает программу по ссылке.
pub const OPEN_FLAG: &str = "--eh-open";

/// Что открыть по нажатию на уведомление.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// Просто показать окно
    Home,
    /// Раздел обновлений Editor Helper (в настройках)
    Updates,
    /// Раздел «Установленное» (доступные обновления программ)
    Installed,
    /// Карточка ресурса
    Resource(String),
    /// Ответ на открытый вопрос о запуске установщика: ключ вопроса и «установить» / «позже»
    Launch { token: String, install: bool },
}

/// Id ресурса из каталога: буквы, цифры, «-», «_», «.», «@» (версия карточки).
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 160 && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@'))
}

fn valid_token(token: &str) -> bool {
    token.len() == 32 && token.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

/// Одноразовый ключ вопроса о запуске (128 случайных бит).
pub fn new_token() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

impl Target {
    pub fn to_uri(&self) -> String {
        match self {
            Target::Home => format!("{SCHEME}:open"),
            Target::Updates => format!("{SCHEME}:open?page=updates"),
            Target::Installed => format!("{SCHEME}:open?page=installed"),
            Target::Resource(id) => format!("{SCHEME}:open?resource={id}"),
            Target::Launch { token, install } => format!("{SCHEME}:launch?{}={token}", if *install { "install" } else { "later" }),
        }
    }

    /// Разбор ссылки. Её может открыть и браузер, поэтому разбор строгий: известные
    /// разделы и id ресурса из разрешённых символов, всё остальное — отказ.
    pub fn parse(uri: &str) -> Option<Target> {
        let rest = uri.trim().strip_prefix(SCHEME)?.strip_prefix(':')?.trim_start_matches('/');
        let (action, query) = rest.split_once('?').unwrap_or((rest, ""));
        let action = action.trim_end_matches('/');
        if action.eq_ignore_ascii_case("launch") {
            let (key, token) = query.split_once('=')?;
            return match key {
                "install" | "later" if valid_token(token) => Some(Target::Launch { token: token.to_string(), install: key == "install" }),
                _ => None,
            };
        }
        if !action.eq_ignore_ascii_case("open") {
            return None;
        }
        if query.is_empty() {
            return Some(Target::Home);
        }
        let (key, value) = query.split_once('=')?;
        match (key, value) {
            ("page", "updates") => Some(Target::Updates),
            ("page", "installed") => Some(Target::Installed),
            ("resource", id) if valid_id(id) => Some(Target::Resource(id.to_string())),
            _ => None,
        }
    }
}

/// Уведомление: заголовок, одна-две строки, кнопки и что открыть по нажатию.
pub struct Toast {
    /// Ключ: повторное уведомление с тем же ключом заменяет прежнее, а не добавляет второе
    pub tag: String,
    pub title: String,
    pub lines: Vec<String>,
    /// Кнопка, открывающая `target`
    pub button: Option<String>,
    pub target: Target,
    /// Кнопки со своими ссылками (вместо `button`)
    pub actions: Vec<(String, Target)>,
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if (c as u32) < 0x20 && c != '\n' && c != '\t' => {}
            c => out.push(c),
        }
    }
    out
}

impl Toast {
    /// Разметка уведомления (схема ToastGeneric).
    pub fn xml(&self, logo: Option<&Path>) -> String {
        let uri = xml_escape(&self.target.to_uri());
        let mut x = format!("<toast launch=\"{uri}\" activationType=\"protocol\"><visual><binding template=\"ToastGeneric\">");
        x += &format!("<text>{}</text>", xml_escape(&self.title));
        for line in self.lines.iter().take(2) {
            x += &format!("<text>{}</text>", xml_escape(line));
        }
        if let Some(logo) = logo {
            x += &format!("<image placement=\"appLogoOverride\" hint-crop=\"circle\" src=\"{}\"/>", xml_escape(&logo.display().to_string()));
        }
        x += "</binding></visual>";
        let mut actions: Vec<(String, String)> = self.actions.iter().map(|(text, target)| (text.clone(), target.to_uri())).collect();
        if actions.is_empty() {
            actions.extend(self.button.iter().map(|b| (b.clone(), self.target.to_uri())));
        }
        if !actions.is_empty() {
            x += "<actions>";
            for (text, link) in actions.iter().take(5) {
                x += &format!("<action content=\"{}\" activationType=\"protocol\" arguments=\"{}\"/>", xml_escape(text), xml_escape(link));
            }
            x += "</actions>";
        }
        x += "</toast>";
        x
    }

    /// Ключ уведомления для Windows: не длиннее 64 символов.
    fn windows_tag(&self) -> String {
        if self.tag.len() <= 64 {
            return self.tag.clone();
        }
        use sha2::Digest;
        hex::encode(&sha2::Sha256::digest(self.tag.as_bytes())[..16])
    }
}

/// Почему уведомление не показано.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// Уведомления выключены пользователем, политикой или для приложения
    Disabled(String),
    /// Нет WinRT или ошибка Windows
    Error(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Disabled(why) => write!(f, "notifications are disabled ({why})"),
            Failure::Error(e) => write!(f, "{e}"),
        }
    }
}

/// Значок уведомлений: фирменная картинка рядом с данными пользователя.
fn logo_path() -> PathBuf {
    eh_client::paths::user_data().join("notification-logo.png")
}

/// Проверка и подготовка: регистрация в HKCU (название и значок уведомлений, ссылки
/// `editorhelper:`), файл значка. Без прав администратора; повторный вызов ничего не
/// меняет, если всё уже записано.
#[cfg(windows)]
pub fn register(exe: &Path) -> Result<(), String> {
    static LOGO: &[u8] = include_bytes!("../ui/img/avatar.png");
    let logo = logo_path();
    if std::fs::read(&logo).ok().as_deref() != Some(LOGO) {
        if let Some(dir) = logo.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        std::fs::write(&logo, LOGO).map_err(|e| format!("notification logo: {e}"))?;
    }
    let exe_s = exe.display().to_string();
    let aumid_key = format!("Software\\Classes\\AppUserModelId\\{AUMID}");
    reg::set(&aumid_key, "DisplayName", "Editor Helper")?;
    reg::set(&aumid_key, "IconUri", &logo.display().to_string())?;
    let scheme_key = format!("Software\\Classes\\{SCHEME}");
    reg::set(&scheme_key, "", "URL:Editor Helper")?;
    reg::set(&scheme_key, "URL Protocol", "")?;
    reg::set(&format!("{scheme_key}\\DefaultIcon"), "", &format!("\"{exe_s}\",0"))?;
    reg::set(&format!("{scheme_key}\\shell\\open\\command"), "", &format!("\"{exe_s}\" {OPEN_FLAG} \"%1\""))?;
    Ok(())
}

/// Показать уведомление. Блокирует поток на время вызова WinRT (десятки миллисекунд при
/// первом), поэтому вызывается из фонового потока.
#[cfg(windows)]
pub fn show(toast: &Toast) -> Result<(), Failure> {
    use windows::core::HSTRING;
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{NotificationSetting, ToastNotification, ToastNotificationManager};
    let err = |e: windows::core::Error| Failure::Error(format!("{:#x}: {}", e.code().0, e.message()));
    // Поток пула: WinRT нужен инициализированный COM (повторный вызов безвреден)
    // SAFETY: инициализация COM текущего потока; парный CoUninitialize не нужен — поток пула живёт долго
    unsafe { windows_sys::Win32::System::Com::CoInitializeEx(std::ptr::null(), windows_sys::Win32::System::Com::COINIT_MULTITHREADED as u32) };
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID)).map_err(err)?;
    match notifier.Setting() {
        Ok(NotificationSetting::Enabled) => {}
        Ok(NotificationSetting::DisabledForApplication) => return Err(Failure::Disabled("for Editor Helper".into())),
        Ok(NotificationSetting::DisabledForUser) => return Err(Failure::Disabled("for the user".into())),
        Ok(NotificationSetting::DisabledByGroupPolicy) => return Err(Failure::Disabled("by group policy".into())),
        Ok(NotificationSetting::DisabledByManifest) => return Err(Failure::Disabled("by manifest".into())),
        Ok(other) => return Err(Failure::Disabled(format!("setting {}", other.0))),
        // Настройку не всегда можно прочитать (незарегистрированный id) — пробуем показать
        Err(_) => {}
    }
    let logo = logo_path();
    let xml = XmlDocument::new().map_err(err)?;
    xml.LoadXml(&HSTRING::from(toast.xml(logo.is_file().then_some(logo.as_path())))).map_err(err)?;
    let notification = ToastNotification::CreateToastNotification(&xml).map_err(err)?;
    let _ = notification.SetTag(&HSTRING::from(toast.windows_tag()));
    let _ = notification.SetGroup(&HSTRING::from("editor-helper"));
    notifier.Show(&notification).map_err(err)
}

#[cfg(not(windows))]
pub fn register(_exe: &Path) -> Result<(), String> {
    Err("not supported".into())
}

#[cfg(not(windows))]
pub fn show(_toast: &Toast) -> Result<(), Failure> {
    Err(Failure::Error("not supported".into()))
}

/// Вторая копия: передать ссылку уже запущенной программе (её окну). true — передано.
#[cfg(windows)]
pub fn forward_to_running(hwnd: isize, uri: &str) -> bool {
    use windows_sys::Win32::System::DataExchange::COPYDATASTRUCT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_COPYDATA};
    let data: Vec<u16> = uri.encode_utf16().collect();
    let cds = COPYDATASTRUCT { dwData: COPYDATA_OPEN, cbData: (data.len() * 2) as u32, lpData: data.as_ptr() as *mut _ };
    let mut result = 0usize;
    // Первая копия сможет вывести окно на передний план: право на это есть у процесса,
    // который запустил пользователь нажатием
    // SAFETY: разрешение для любого процесса; сообщение с данными, живущими до возврата
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(u32::MAX);
        SendMessageTimeoutW(hwnd as _, WM_COPYDATA, 0, &cds as *const COPYDATASTRUCT as isize, SMTO_ABORTIFHUNG, 5000, &mut result) != 0 && result == 1
    }
}

/// Метка WM_COPYDATA со ссылкой из уведомления.
pub const COPYDATA_OPEN: usize = 0x4548_4f50; // "EHOP"

#[cfg(windows)]
mod reg {
    use windows_sys::Win32::System::Registry::*;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Строковое значение в HKCU (ключ создаётся). Пустое имя — значение по умолчанию.
    pub fn set(key: &str, name: &str, value: &str) -> Result<(), String> {
        if get(key, name).as_deref() == Some(value) {
            return Ok(());
        }
        let mut h: HKEY = std::ptr::null_mut();
        let k = wide(key);
        // SAFETY: создание/открытие собственного ключа HKCU с правом записи
        let rc = unsafe { RegCreateKeyExW(HKEY_CURRENT_USER, k.as_ptr(), 0, std::ptr::null(), 0, KEY_SET_VALUE, std::ptr::null(), &mut h, std::ptr::null_mut()) };
        if rc != 0 {
            return Err(format!("registry {key}: error {rc}"));
        }
        let n = wide(name);
        let v = wide(value);
        // SAFETY: REG_SZ с завершающим нулём, размер в байтах
        let rc = unsafe { RegSetValueExW(h, if name.is_empty() { std::ptr::null() } else { n.as_ptr() }, 0, REG_SZ, v.as_ptr() as *const u8, (v.len() * 2) as u32) };
        unsafe { RegCloseKey(h) };
        if rc != 0 {
            return Err(format!("registry {key}\\{name}: error {rc}"));
        }
        Ok(())
    }

    pub fn get(key: &str, name: &str) -> Option<String> {
        let k = wide(key);
        let n = wide(name);
        let mut buf = vec![0u16; 2048];
        let mut size = (buf.len() * 2) as u32;
        // SAFETY: чтение строкового значения в буфер известного размера
        let rc = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                k.as_ptr(),
                if name.is_empty() { std::ptr::null() } else { n.as_ptr() },
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr() as *mut _,
                &mut size,
            )
        };
        if rc != 0 {
            return None;
        }
        let len = (size as usize / 2).saturating_sub(1);
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_round_trip_and_reject_anything_else() {
        for t in [Target::Home, Target::Updates, Target::Installed, Target::Resource("adobe-after-effects-2020-d9b84f8d@b".into())] {
            assert_eq!(Target::parse(&t.to_uri()), Some(t.clone()), "{t:?}");
        }
        assert_eq!(Target::parse("editorhelper://open/"), Some(Target::Home), "форма с // из браузера");
        for bad in [
            "editorhelper:install?resource=x",
            "editorhelper:open?resource=../../x",
            "editorhelper:open?resource=a b",
            "editorhelper:open?page=admin",
            "editorhelper:open?resource=",
            "http://example.com",
            "editorhelper:open?resource=x&run=1",
            "editorhelper:launch?install=1",
            "editorhelper:launch?install=0123456789ABCDEF0123456789ABCDEF",
            "editorhelper:launch?run=0123456789abcdef0123456789abcdef",
            "editorhelper:launch?install=0123456789abcdef0123456789abcdef&x=1",
        ] {
            assert_eq!(Target::parse(bad), None, "{bad}");
        }
        let token = new_token();
        for install in [true, false] {
            let t = Target::Launch { token: token.clone(), install };
            assert_eq!(Target::parse(&t.to_uri()), Some(t));
        }
        assert_ne!(new_token(), token, "ключ каждый раз новый");
    }

    #[test]
    fn launch_toast_has_install_and_later_buttons() {
        let token = new_token();
        let t = Toast {
            tag: "launch:x".into(),
            title: "Editor Helper".into(),
            lines: vec!["After Effects успешно скачан.".into()],
            button: None,
            target: Target::Resource("x".into()),
            actions: vec![
                ("Установить".into(), Target::Launch { token: token.clone(), install: true }),
                ("Позже".into(), Target::Launch { token: token.clone(), install: false }),
            ],
        };
        let x = t.xml(None);
        assert!(x.contains(&format!("<action content=\"Установить\" activationType=\"protocol\" arguments=\"editorhelper:launch?install={token}\"/>")), "{x}");
        assert!(x.contains(&format!("arguments=\"editorhelper:launch?later={token}\"")));
        assert!(x.contains("launch=\"editorhelper:open?resource=x\""));
    }

    #[test]
    fn toast_markup_is_escaped_and_points_to_target() {
        let t = Toast {
            tag: "update:1.0.1".into(),
            title: "Editor Helper".into(),
            lines: vec!["Доступно <новое> обновление & \"всё\"".into(), "Версия 1.0.1".into(), "лишняя строка".into()],
            button: Some("Открыть Editor Helper".into()),
            target: Target::Updates,
            actions: vec![],
        };
        let x = t.xml(None);
        assert!(x.contains("launch=\"editorhelper:open?page=updates\" activationType=\"protocol\""));
        assert!(x.contains("Доступно &lt;новое&gt; обновление &amp; &quot;всё&quot;"));
        assert!(!x.contains("лишняя"), "не больше двух строк текста");
        assert!(x.contains("<action content=\"Открыть Editor Helper\""));
        let long = Toast { tag: "x".repeat(100), ..t };
        assert_eq!(long.windows_tag().len(), 32);
    }
}
