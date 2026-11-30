//! Онлайн-установка: всегда последняя стабильная версия с GitHub.
//!
//! Установщик без вшитого пакета приложения (`EditorHelper_Setup.exe`) сам узнаёт
//! последнюю стабильную версию: читает список релизов через GitHub Releases API, отбрасывает
//! черновики, предварительные и версии с суффиксом (`-beta.1`), сравнивает номера по SemVer
//! (а не по дате или строке тега) и берёт наибольший, в котором есть полный установщик
//! `EditorHelper-Setup-<версия>.exe` с `.sha256` и `.sig`. До установки файл сверяется с
//! суммой и подписью по ключу обновлений, вшитому в установщик (тот же, которому доверяют
//! приложение и обновлятор): изменённый или чужой файл не установится, даже если подменить
//! ответ GitHub. Подпись покрывает и номер версии, а версия ниже собственной версии
//! установщика не ставится — откат на старую подписанную сборку не пройдёт.
//!
//! Поэтому сам `EditorHelper_Setup.exe` не нужно пересобирать к каждому выпуску: он
//! ставит то, что опубликовано позже него.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use eh_shared::update_signature::{self, VerifyResult};
use eh_shared::SemVer;
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// Репозиторий стабильных версий.
pub const REPOSITORY: &str = "editorhelper/Editor-Helper";
const GITHUB_API: &str = "https://api.github.com";
/// Больше полный установщик быть не может: защита от бесконечной загрузки.
const MAX_INSTALLER_BYTES: u64 = 1 << 30;

#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub version: String,
    pub installer_name: String,
    pub installer_url: String,
    pub size: u64,
    pub checksum_url: String,
    pub signature_url: String,
}

#[derive(Deserialize)]
struct GhRelease {
    #[serde(default)]
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    #[serde(default)]
    name: String,
    #[serde(default)]
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// Адрес API: настоящий GitHub; для проверок — `EH_SETUP_RELEASES_API` (только localhost).
fn api_base() -> String {
    match std::env::var("EH_SETUP_RELEASES_API") {
        Ok(v) if is_local(&v) => v.trim_end_matches('/').to_string(),
        _ => GITHUB_API.into(),
    }
}

fn is_local(url: &str) -> bool {
    url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:")
}

/// Скачивать можно только по https (http — лишь с локальным API проверок).
fn allowed_url(url: &str) -> bool {
    url.starts_with("https://") || (is_local(&api_base()) && is_local(url))
}

fn client(timeout: Option<Duration>) -> Result<reqwest::blocking::Client, String> {
    let mut b = reqwest::blocking::Client::builder()
        .user_agent(format!("EditorHelperSetup/{}", crate::engine::PRODUCT_VERSION))
        .connect_timeout(Duration::from_secs(20));
    if let Some(t) = timeout {
        b = b.timeout(t);
    }
    b.build().map_err(|e| format!("Не удалось подготовить соединение: {e}"))
}

fn network(e: reqwest::Error) -> String {
    if e.is_timeout() {
        "Сервер GitHub не ответил вовремя. Проверьте подключение к интернету и повторите.".into()
    } else if e.is_connect() {
        "Нет связи с GitHub. Проверьте подключение к интернету (и прокси, если он используется) и повторите.".into()
    } else {
        format!("Ошибка сети: {}", e.without_url())
    }
}

fn network_io(e: std::io::Error) -> String {
    format!("Соединение с GitHub оборвалось: {e}. Повторите.")
}

/// Выбор файлов из ответа GitHub: установщик и его `.sha256`, `.sig` — все три обязательны.
fn pick(release: GhRelease) -> Result<Release, String> {
    if release.draft || release.prerelease {
        return Err("Последний релиз на GitHub не является стабильным.".into());
    }
    let version = SemVer::parse(&release.tag_name)
        .filter(|v| v.pre_release.is_none())
        .ok_or_else(|| format!("Непонятная версия последнего релиза: «{}».", release.tag_name))?
        .to_string();
    let exact = format!("EditorHelper-Setup-{version}.exe");
    let installer = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(&exact))
        .or_else(|| {
            release.assets.iter().find(|a| {
                let l = a.name.to_lowercase();
                l.starts_with("editorhelper-setup-") && l.ends_with(".exe")
            })
        })
        .ok_or_else(|| format!("В релизе {version} нет установщика Editor Helper."))?;
    let sibling = |suffix: &str| {
        release.assets.iter().find(|a| a.name.eq_ignore_ascii_case(&format!("{}{suffix}", installer.name))).map(|a| a.browser_download_url.clone())
    };
    let (Some(checksum_url), Some(signature_url)) = (sibling(".sha256"), sibling(".sig")) else {
        return Err(format!("В релизе {version} нет контрольной суммы или подписи установщика — устанавливать его небезопасно."));
    };
    for url in [&installer.browser_download_url, &checksum_url, &signature_url] {
        if !allowed_url(url) {
            return Err("Релиз содержит небезопасную ссылку на файл.".into());
        }
    }
    Ok(Release {
        version,
        installer_name: installer.name.clone(),
        installer_url: installer.browser_download_url.clone(),
        size: installer.size,
        checksum_url,
        signature_url,
    })
}

/// Стабильная версия из тега: «v1.2.0» → 1.2.0; «v1.3.0-beta.1» и непонятные — None.
fn stable_version(tag: &str) -> Option<SemVer> {
    SemVer::parse(tag).filter(|v| v.pre_release.is_none())
}

/// Наибольшая стабильная версия с полным набором файлов. Новее, но без файлов (релиз ещё
/// собирается или файлы потеряны) — пропускается в пользу предыдущей. Версия ниже `floor`
/// (собственной версии установщика) не выбирается: это был бы откат.
fn select(releases: Vec<GhRelease>, floor: Option<&SemVer>) -> Result<Release, String> {
    let mut stable: Vec<(SemVer, GhRelease)> =
        releases.into_iter().filter(|r| !r.draft && !r.prerelease).filter_map(|r| stable_version(&r.tag_name).map(|v| (v, r))).collect();
    if stable.is_empty() {
        return Err("На GitHub пока нет опубликованной стабильной версии Editor Helper.".into());
    }
    stable.sort_by(|a, b| b.0.cmp(&a.0));
    let mut first_problem = None;
    for (version, release) in stable {
        if floor.is_some_and(|f| &version < f) {
            break;
        }
        match pick(release) {
            Ok(r) => return Ok(r),
            Err(e) => {
                crate::log(&format!("release {version} skipped: {e}"));
                first_problem.get_or_insert(e);
            }
        }
    }
    Err(first_problem.unwrap_or_else(|| "На GitHub нет стабильной версии новее этого установщика — установка отменена.".into()))
}

/// Нижняя граница: версия самого установщика (без суффикса предварительной).
fn own_floor() -> Option<SemVer> {
    let v = SemVer::parse(crate::engine::PRODUCT_VERSION)?;
    SemVer::parse(&format!("{}.{}.{}", v.major, v.minor, v.patch))
}

/// Последний стабильный релиз.
pub fn latest() -> Result<Release, String> {
    let url = format!("{}/repos/{REPOSITORY}/releases?per_page=50", api_base());
    let mut attempt = 0;
    let r = loop {
        let sent = client(Some(Duration::from_secs(30)))?.get(&url).header("Accept", "application/vnd.github+json").send();
        match sent {
            Ok(r) if r.status().is_server_error() && attempt < 2 => {}
            Ok(r) => break r,
            Err(e) if (e.is_timeout() || e.is_connect()) && attempt < 2 => {}
            Err(e) => return Err(network(e)),
        }
        attempt += 1;
        std::thread::sleep(Duration::from_millis(800 * (1 << attempt)));
    };
    match r.status().as_u16() {
        200 => {}
        404 => return Err("Репозиторий Editor Helper на GitHub не найден. Повторите позже.".into()),
        403 | 429 => return Err("GitHub временно ограничил запросы с этого адреса. Повторите через несколько минут.".into()),
        code => return Err(format!("GitHub ответил ошибкой {code}. Повторите позже.")),
    }
    let mut text = Vec::new();
    r.take(8 * 1024 * 1024).read_to_end(&mut text).map_err(network_io)?;
    let body: Vec<GhRelease> = serde_json::from_slice(&text).map_err(|_| "GitHub вернул непонятный ответ о релизах.".to_string())?;
    select(body, own_floor().as_ref())
}

fn small_text(url: &str) -> Result<String, String> {
    let r = client(Some(Duration::from_secs(30)))?.get(url).send().map_err(network)?;
    if !r.status().is_success() {
        return Err(format!("Не удалось скачать служебный файл релиза ({}).", r.status().as_u16()));
    }
    let mut text = String::new();
    r.take(16 * 1024).read_to_string(&mut text).map_err(|_| "Служебный файл релиза повреждён.".to_string())?;
    Ok(text)
}

/// Первые 64 hex-символа файла `.sha256` (формат `sha256sum`).
fn parse_checksum(text: &str) -> Option<String> {
    let token = text.split_whitespace().next()?.trim_start_matches('\u{feff}').to_lowercase();
    (token.len() == 64 && token.chars().all(|c| c.is_ascii_hexdigit())).then_some(token)
}

/// Ключи подписи релизов. Сборка с `test-release-key` (только для стенда проверок, не для
/// выпуска) дополнительно доверяет тестовому ключу из `EH_TEST_RELEASE_PUBKEY` при сборке.
fn trusted_keys() -> Vec<&'static str> {
    #[allow(unused_mut)]
    let mut keys: Vec<&'static str> = update_signature::TRUSTED_UPDATE_KEYS.to_vec();
    #[cfg(feature = "test-release-key")]
    keys.push(env!("EH_TEST_RELEASE_PUBKEY"));
    keys
}

/// Сообщение об отмене загрузки пользователем.
pub const CANCELLED: &str = "Загрузка отменена. Нажмите «Повторить», чтобы начать заново.";

/// Скачивание полного установщика в `dir` с проверкой суммы и подписи.
/// `progress(загружено, всего)`; всего = 0, если размер заранее неизвестен.
/// `cancelled()` проверяется на каждом блоке: недокачанный файл удаляется.
pub fn download(release: &Release, dir: &Path, progress: &dyn Fn(u64, u64), cancelled: &dyn Fn() -> bool) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("Не удалось создать временную папку: {e}"))?;
    // Файл ложится во временную папку, а затем распаковывается в папку установки
    if let Some(free) = crate::sys::free_space(dir) {
        let need = release.size.saturating_mul(2) + 64 * 1024 * 1024;
        if release.size > 0 && free < need {
            return Err(format!("Недостаточно места на диске с временной папкой: нужно ~{} МБ, свободно {} МБ.", need / 1048576, free / 1048576));
        }
    }
    let expected = parse_checksum(&small_text(&release.checksum_url)?).ok_or("Контрольная сумма в релизе повреждена.")?;
    let signature = small_text(&release.signature_url)?;

    // Имя файла — только из проверенного шаблона, без путей
    let name = release.installer_name.rsplit(['/', '\\']).next().unwrap_or("EditorHelper-Setup.exe").to_string();
    let target = dir.join(&name);
    let partial = dir.join(format!("{name}.part"));
    let mut r = client(None)?.get(&release.installer_url).send().map_err(network)?;
    if !r.status().is_success() {
        return Err(format!("Не удалось скачать установщик ({}).", r.status().as_u16()));
    }
    let total = r.content_length().unwrap_or(release.size);
    if total > MAX_INSTALLER_BYTES {
        return Err("Файл установщика неожиданно большой — загрузка отменена.".into());
    }
    let mut file = std::fs::File::create(&partial).map_err(|e| format!("Не удалось записать файл: {e}"))?;
    let mut hasher = Sha256::new();
    let mut done = 0u64;
    let mut buf = vec![0u8; 1 << 16];
    loop {
        if cancelled() {
            drop(file);
            let _ = std::fs::remove_file(&partial);
            return Err(CANCELLED.into());
        }
        let n = match r.read(&mut buf) {
            Ok(n) => n,
            Err(e) => {
                drop(file);
                let _ = std::fs::remove_file(&partial);
                return Err(format!("Загрузка прервалась: {e}. Проверьте подключение и нажмите «Повторить»."));
            }
        };
        if n == 0 {
            break;
        }
        done += n as u64;
        let written = if done > MAX_INSTALLER_BYTES {
            Err("Файл установщика неожиданно большой — загрузка отменена.".to_string())
        } else {
            hasher.update(&buf[..n]);
            file.write_all(&buf[..n]).map_err(|e| format!("Не удалось записать файл: {e}"))
        };
        if let Err(e) = written {
            drop(file);
            let _ = std::fs::remove_file(&partial);
            return Err(e);
        }
        progress(done, total);
    }
    if let Err(e) = file.flush() {
        drop(file);
        let _ = std::fs::remove_file(&partial);
        return Err(format!("Не удалось записать файл: {e}"));
    }
    drop(file);
    if total > 0 && done != total {
        let _ = std::fs::remove_file(&partial);
        return Err("Загрузка оборвалась. Повторите.".into());
    }
    let actual = hex::encode(hasher.finalize());
    if actual != expected {
        let _ = std::fs::remove_file(&partial);
        return Err("Скачанный файл не совпал с контрольной суммой релиза. Повторите загрузку.".into());
    }
    match update_signature::verify(trusted_keys(), &signature, &release.version, &actual, &name) {
        VerifyResult::Valid => {}
        _ => {
            let _ = std::fs::remove_file(&partial);
            return Err("Подпись установщика не прошла проверку — файл не установлен. Сообщите в поддержку.".into());
        }
    }
    std::fs::rename(&partial, &target).map_err(|e| format!("Не удалось сохранить файл: {e}"))?;
    Ok(target)
}
