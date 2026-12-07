//! Обновления приложения (перенос UpdateService.cs и UpdateLauncher.cs). Клиент
//! спрашивает свой сервер, а не GitHub. Установщик принимается, только если совпали и
//! SHA-256, и подпись ECDSA (ключ вшит, формат EHUPD1 общий с C#-утилитой подписи).

use crate::lang::t;
use crate::tf;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use serde::Deserialize;
use sha2::Digest;
use tokio::io::AsyncWriteExt;

use eh_shared::release_notes::ReleaseNotes;
use eh_shared::update_signature::{self, VerifyResult};
use eh_shared::SemVer;

use crate::cancel::CancelFlag;
use crate::session::SessionService;

/// Доверенные ключи подписи обновлений (общие с обновлятором, см. eh_shared).
pub const TRUSTED_KEYS: &[&str] = update_signature::TRUSTED_UPDATE_KEYS;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct UpdateRelease {
    pub tag: String,
    pub version: String,
    pub title: String,
    /// Описание релиза: русская часть (или весь текст, если он один на оба языка).
    pub notes: String,
    /// Английская часть описания; пусто, если её нет.
    pub notes_en: String,
    pub html_url: String,
    pub prerelease: bool,
    /// Канал раздачи релиза ("stable" или "beta"): по нему применяются пауза и проблемные
    /// версии из политики. Это источник релиза, а не канал пользователя.
    pub channel: String,
    pub installer_url: String,
    pub installer_name: String,
    pub size_bytes: i64,
    pub published_at: Option<String>,
}

impl UpdateRelease {
    /// Есть что ставить: ссылка и установщик именно этой версии.
    pub fn has_installer(&self) -> bool {
        !self.installer_url.trim().is_empty()
            && is_safe_installer_name(&self.installer_name)
            && self.installer_name.eq_ignore_ascii_case(&eh_shared::update_policy::expected_installer_name(&self.version))
    }

    /// Описание на языке интерфейса; если на нём ничего не написано — на другом.
    pub fn notes_for(&self, english: bool) -> &str {
        let (own, other) = if english { (&self.notes_en, &self.notes) } else { (&self.notes, &self.notes_en) };
        if own.trim().is_empty() {
            other
        } else {
            own
        }
    }
}

/// Ограничения раздачи одного канала из подписанной политики.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ChannelLimits {
    pub paused: bool,
    pub blocked: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Limits {
    pub stable: ChannelLimits,
    pub beta: ChannelLimits,
}

impl Limits {
    pub fn channel_mut(&mut self, channel: &str) -> &mut ChannelLimits {
        if channel == "beta" {
            &mut self.beta
        } else {
            &mut self.stable
        }
    }

    /// Раздача канала этого релиза не остановлена, и версия не помечена проблемной.
    pub fn allows(&self, release: &UpdateRelease) -> bool {
        let limits = if release.channel == "beta" { &self.beta } else { &self.stable };
        !limits.paused && !limits.blocked.iter().any(|b| SemVer::parse(b).zip(SemVer::parse(&release.version)).is_some_and(|(x, y)| x == y))
    }
}

/// Решение по итогам проверки.
#[derive(Debug, Clone, PartialEq)]
pub enum Choice {
    /// Переход вперёд.
    Update(UpdateRelease),
    /// Обновлять нечем. `older` — новейший из предложенных релизов, если он старше
    /// установленной версии: понижения не будет.
    UpToDate { older: Option<UpdateRelease> },
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct UpdateCheck {
    pub stable: Option<UpdateRelease>,
    pub beta: Option<UpdateRelease>,
    pub beta_allowed: bool,
    /// Сервер не смог получить один из списков релизов: предложено то, что есть.
    pub beta_unavailable: bool,
}

impl UpdateCheck {
    /// Новейший из предложенных релизов; бета учитывается только с бета-доступом. При
    /// равных версиях — стабильный.
    pub fn candidate(&self) -> Option<&UpdateRelease> {
        self.newest(|_| true).map(|(_, r)| r)
    }

    fn newest(&self, fits: impl Fn(&UpdateRelease) -> bool) -> Option<(SemVer, &UpdateRelease)> {
        // max_by при равенстве берёт последний: стабильный идёт вторым
        [self.beta.as_ref().filter(|_| self.beta_allowed), self.stable.as_ref()]
            .into_iter()
            .flatten()
            .filter(|r| fits(r))
            .filter_map(|r| SemVer::parse(&r.version).map(|v| (v, r)))
            .max_by(|a, b| a.0.cmp(&b.0))
    }

    /// Чьи политики раздачи нужны: stable касается всех, бета — ещё и тестировщиков.
    pub fn policy_channels(&self) -> &'static [&'static str] {
        if self.beta_allowed {
            &["stable", "beta"]
        } else {
            &["stable"]
        }
    }

    /// Что делать установленной версии `current`. Бета-канал — доступ ко всем обновлениям:
    /// берётся новейший релиз, стабильный он или предварительный. Релиз без установщика, с
    /// непонятной версией, остановленный или проблемный не заслоняет остальные. Назад
    /// версия не идёт никогда.
    pub fn choose(&self, current: &str, limits: &Limits) -> Choice {
        let Some(installed) = SemVer::parse(current) else { return Choice::UpToDate { older: None } };
        match self.newest(|r| r.has_installer() && limits.allows(r)) {
            Some((version, release)) if version > installed => Choice::Update(release.clone()),
            Some((version, release)) if version < installed => Choice::UpToDate { older: Some(release.clone()) },
            _ => Choice::UpToDate { older: None },
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawRelease {
    tag: Option<String>,
    title: Option<String>,
    notes: Option<String>,
    #[serde(rename = "notesEn")]
    notes_en: Option<String>,
    prerelease: bool,
    channel: Option<String>,
    #[serde(rename = "installerUrl")]
    installer_url: Option<String>,
    #[serde(rename = "installerName")]
    installer_name: Option<String>,
    #[serde(rename = "sizeBytes")]
    size_bytes: i64,
    #[serde(rename = "htmlUrl")]
    html_url: Option<String>,
    #[serde(rename = "publishedAt")]
    published_at: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawBeta {
    release: Option<RawRelease>,
    unavailable: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawCheck {
    stable: Option<RawRelease>,
    beta: Option<RawBeta>,
}

/// `section` — раздел ответа: прежний сервер канал релиза не называет, там он совпадает
/// с разделом.
fn parse_release(raw: Option<RawRelease>, section: &str) -> Option<UpdateRelease> {
    let raw = raw?;
    let tag = raw.tag.filter(|t| !t.trim().is_empty())?;
    let version = tag.trim().trim_start_matches(['v', 'V']).to_string();
    let channel = raw.channel.map(|c| c.trim().to_lowercase()).filter(|c| c == "stable" || c == "beta").unwrap_or_else(|| section.to_string());
    // прежний сервер отдаёт описание целиком, с метками языков
    let notes = ReleaseNotes::parse(&raw.notes.unwrap_or_default());
    Some(UpdateRelease {
        title: raw.title.unwrap_or_else(|| tag.clone()),
        notes_en: raw.notes_en.filter(|n| !n.trim().is_empty()).unwrap_or(notes.en),
        notes: notes.ru,
        html_url: raw.html_url.unwrap_or_default(),
        prerelease: raw.prerelease,
        channel,
        installer_url: raw.installer_url.unwrap_or_default(),
        installer_name: raw.installer_name.unwrap_or_default(),
        size_bytes: raw.size_bytes,
        published_at: raw.published_at,
        version,
        tag,
    })
}

/// Имя установщика приходит с сервера: только простое имя нашего установщика.
pub fn is_safe_installer_name(name: &str) -> bool {
    let l = name.to_lowercase();
    !name.trim().is_empty()
        && !name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        && !name.chars().any(|c| c.is_control())
        && l.starts_with("editorhelper-setup-")
        && l.ends_with(".exe")
}

/// Скачанный и проверенный установщик.
#[derive(Debug, Clone, PartialEq)]
pub struct VerifiedInstaller {
    pub path: PathBuf,
    pub sha256: String,
    pub signature: String,
}

pub struct UpdateService {
    base_url: String,
    session: Arc<SessionService>,
    http: reqwest::Client,
    trusted: Vec<String>,
    retry_delays: Vec<Duration>,
}

async fn error_text(r: reqwest::Response, fallback: &str) -> String {
    let status = r.status().as_u16();
    let text = r.text().await.unwrap_or_default();
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| v.get("message").and_then(|m| m.as_str()).filter(|m| !m.is_empty()).map(crate::remote_text::localize))
        .unwrap_or_else(|| format!("{fallback} (HTTP {status})"))
}

impl UpdateService {
    pub fn new(base_url: &str, session: Arc<SessionService>) -> Result<UpdateService, String> {
        Self::with(base_url, session, TRUSTED_KEYS.iter().map(|s| s.to_string()).collect(), vec![Duration::from_secs(1), Duration::from_secs(3)])
    }

    pub fn with(base_url: &str, session: Arc<SessionService>, trusted: Vec<String>, retry_delays: Vec<Duration>) -> Result<UpdateService, String> {
        if !crate::session::is_secure_url(base_url) {
            return Err(t(
                "Адрес сервера должен начинаться с https:// (http допустим только для localhost).",
                "The server address must start with https:// (http is allowed only for localhost).",
            )
            .into());
        }
        Ok(UpdateService {
            base_url: base_url.trim().trim_end_matches('/').to_string(),
            session,
            http: reqwest::Client::builder().timeout(Duration::from_secs(600)).build().map_err(|e| e.to_string())?,
            trusted,
            retry_delays,
        })
    }

    pub fn current_version() -> String {
        SemVer::parse(crate::VERSION).map(|v| v.to_string()).unwrap_or_else(|| "0.0.0".into())
    }

    pub async fn check(&self, beta: bool) -> Result<UpdateCheck, String> {
        eh_shared::diagnostics::info("updates", "Проверка доступных обновлений");
        let url = format!("{}/api/v1/updates/check?channel={}", self.base_url, if beta { "beta" } else { "stable" });
        let r = self.session.authorize(self.http.get(url).timeout(Duration::from_secs(30))).send().await.map_err(|_| {
            t("Не удалось проверить обновления: нет связи с сервером.", "Could not check for updates: no connection to the server.").to_string()
        })?;
        if !r.status().is_success() {
            return Err(error_text(r, t("Не удалось проверить обновления.", "Could not check for updates.")).await);
        }
        let body: RawCheck =
            r.json().await.map_err(|_| t("Сервер обновлений вернул пустой ответ.", "The update server returned an empty response.").to_string())?;
        let beta_allowed = body.beta.is_some();
        let beta_unavailable = body.beta.as_ref().is_some_and(|b| b.unavailable);
        Ok(UpdateCheck {
            stable: parse_release(body.stable, "stable"),
            beta: body.beta.and_then(|b| parse_release(b.release, "beta")),
            beta_allowed,
            beta_unavailable,
        })
    }

    /// Подписанная политика обновлений. None — сервер политику не выдаёт (не настроена).
    pub async fn policy(&self, channel: &str) -> Result<Option<eh_shared::update_policy::SignedPolicy>, String> {
        eh_shared::diagnostics::debug("updates.policy", &format!("Запрос подписанной политики: {channel}"));
        let url = format!("{}/api/v1/updates/policy?channel={channel}", self.base_url);
        let r = self
            .session
            .authorize(self.http.get(url).timeout(Duration::from_secs(30)))
            .send()
            .await
            .map_err(|_| t("нет связи с сервером", "no connection to the server").to_string())?;
        if r.status().as_u16() == 404 {
            return Ok(None);
        }
        if !r.status().is_success() {
            return Err(error_text(r, t("Не удалось получить политику обновлений.", "Could not get the update policy.")).await);
        }
        r.json().await.map(Some).map_err(|_| t("Политика обновлений не разбирается.", "The update policy cannot be parsed.").to_string())
    }

    /// Итог обновления или отката — для статистики в админке. Ошибки не важны.
    pub async fn report(&self, result: &eh_shared::update_job::UpdaterResult) {
        let body = serde_json::json!({
            "channel": result.channel,
            "orderId": (result.kind == "rollback").then_some(&result.id),
            "kind": result.kind,
            "fromVersion": result.from_version,
            "toVersion": result.to_version,
            "status": result.status,
            "error": result.error,
        });
        let url = format!("{}/api/v1/updates/report", self.base_url);
        let _ = self.session.authorize(self.http.post(url).json(&body).timeout(Duration::from_secs(20))).send().await;
    }

    async fn fetch_text(&self, relative: &str) -> Option<String> {
        for attempt in 0..=self.retry_delays.len() {
            match self.session.authorize(self.http.get(format!("{}{relative}", self.base_url)).timeout(Duration::from_secs(30))).send().await {
                Ok(r) if r.status().is_success() => {
                    let t = r.text().await.ok()?.trim().to_string();
                    return (!t.is_empty() && t.len() < 4096).then_some(t);
                }
                Ok(_) => return None,
                Err(_) if attempt < self.retry_delays.len() => tokio::time::sleep(self.retry_delays[attempt]).await,
                Err(_) => return None,
            }
        }
        None
    }

    /// Скачивает установщик и проверяет сумму и подпись. Файл сначала пишется в «.part»
    /// и становится настоящим только после проверок.
    pub async fn download_installer(
        &self,
        release: &UpdateRelease,
        folder: &Path,
        progress: &(dyn Fn(i64, i64) + Sync),
        cancel: &CancelFlag,
    ) -> Result<PathBuf, String> {
        self.download_verified(release, folder, progress, cancel).await.map(|v| v.path)
    }

    /// То же, но с суммой и подписью: их заново проверит обновлятор прямо перед запуском.
    pub async fn download_verified(
        &self,
        release: &UpdateRelease,
        folder: &Path,
        progress: &(dyn Fn(i64, i64) + Sync),
        cancel: &CancelFlag,
    ) -> Result<VerifiedInstaller, String> {
        if release.installer_url.trim().is_empty() {
            return Err(t(
                "В релизе нет установщика для Windows (EditorHelper-Setup-*.exe).",
                "The release has no Windows installer (EditorHelper-Setup-*.exe).",
            )
            .into());
        }
        if !is_safe_installer_name(&release.installer_name) {
            return Err(t("Сервер прислал недопустимое имя установщика.", "The server sent an invalid installer name.").into());
        }
        let needed = release.size_bytes.max(0) * 2;
        if let Some(free) = crate::platform::disk::free_space(folder) {
            if (free as i64) < needed {
                return Err(tf!(
                    "Недостаточно места на диске: требуется ~{} МБ, свободно {} МБ.",
                    "Not enough disk space: ~{} MB needed, {} MB free.",
                    needed / 1024 / 1024,
                    free / 1024 / 1024
                ));
            }
        }
        std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
        let path = folder.join(&release.installer_name);
        let part = PathBuf::from(format!("{}.part", path.display()));
        let checksum = self.fetch_text(&format!("{}.sha256", release.installer_url)).await;
        let expected = checksum
            .and_then(|t| t.split_whitespace().next().map(str::to_string))
            .filter(|h| h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()))
            .map(|h| h.to_lowercase());
        let Some(expected) = expected else {
            return Err(tf!(
                "В релизе {} нет контрольной суммы для {}. Обновление не устанавливается без подтверждения целостности файла.",
                "Release {} has no checksum for {}. The update is not installed without confirming the integrity of the file.",
                release.tag,
                release.installer_name
            ));
        };
        let Some(signature) = self.fetch_text(&format!("{}.sig", release.installer_url)).await else {
            return Err(tf!(
                "Релиз {} не подписан. Обновление не устанавливается без подтверждения подлинности.",
                "Release {} is not signed. The update is not installed without confirming its authenticity.",
                release.tag
            ));
        };
        let result = async {
            let mut attempt = 0;
            loop {
                match self.download_to(release, &part, progress, cancel).await {
                    Ok(()) => break,
                    Err(e) if cancel.is_cancelled() => return Err(e),
                    Err(_) if attempt < self.retry_delays.len() => {
                        let _ = std::fs::remove_file(&part);
                        tokio::time::sleep(self.retry_delays[attempt]).await;
                        attempt += 1;
                    }
                    Err(e) => return Err(e),
                }
            }
            let data = std::fs::read(&part).map_err(|e| e.to_string())?;
            let actual = hex::encode(sha2::Sha256::digest(&data));
            if actual != expected {
                return Err(t("Контрольная сумма установщика не совпала. Файл удалён, обновление не установлено. Повторите попытку позже.", "The installer checksum did not match. The file was deleted, the update was not installed. Try again later.").to_string());
            }
            let keys: Vec<&str> = self.trusted.iter().map(|s| s.as_str()).collect();
            match update_signature::verify(keys, &signature, &release.version, &actual, &release.installer_name) {
                VerifyResult::Valid => {}
                VerifyResult::NoTrustedKeys => return Err(t("В приложении нет ключей для проверки подписи, обновление нельзя подтвердить.", "The app has no keys to verify the signature, the update cannot be confirmed.").into()),
                VerifyResult::Malformed => return Err(t("Подпись обновления повреждена. Файл удалён, обновление не установлено.", "The update signature is damaged. The file was deleted, the update was not installed.").into()),
                VerifyResult::Invalid => {
                    return Err(t("Подпись обновления не совпала: файл не от издателя или версия подменена. Файл удалён, обновление не установлено.", "The update signature did not match: the file is not from the publisher or the version was replaced. The file was deleted, the update was not installed.").into())
                }
            }
            std::fs::rename(&part, &path).map_err(|e| e.to_string())?;
            Ok(VerifiedInstaller { path: path.clone(), sha256: actual, signature: signature.clone() })
        }
        .await;
        if result.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        result
    }

    async fn download_to(&self, release: &UpdateRelease, part: &Path, progress: &(dyn Fn(i64, i64) + Sync), cancel: &CancelFlag) -> Result<(), String> {
        let r = self.session.authorize(self.http.get(format!("{}{}", self.base_url, release.installer_url))).send().await.map_err(|e| e.to_string())?;
        if !r.status().is_success() {
            return Err(error_text(r, t("Не удалось скачать обновление.", "Could not download the update.")).await);
        }
        let total = r.content_length().map(|l| l as i64).unwrap_or(release.size_bytes);
        let mut file = tokio::fs::File::create(part).await.map_err(|e| e.to_string())?;
        let mut received = 0i64;
        let mut stream = r.bytes_stream();
        let result = async {
            while let Some(chunk) = stream.next().await {
                if cancel.is_cancelled() {
                    return Err(t("Загрузка отменена.", "Download cancelled.").to_string());
                }
                let chunk = chunk.map_err(|e| e.to_string())?;
                file.write_all(&chunk).await.map_err(|e| e.to_string())?;
                received += chunk.len() as i64;
                progress(received, total);
            }
            Ok(())
        }
        .await;
        let _ = file.flush().await;
        result?;
        if total > 0 && received != total {
            return Err(tf!("Загрузка прервана: получено {received} из {total} байт.", "Download interrupted: {received} of {total} bytes received."));
        }
        Ok(())
    }
}

/// Запуск проверенного установщика в режиме автообновления: он ждёт выхода приложения,
/// ставит новую версию поверх текущей папки и сам её запускает.
pub fn launch_update(installer: &Path, install_dir: &Path) -> std::io::Result<()> {
    let dir = install_dir.display().to_string();
    std::process::Command::new(installer)
        .args(["--update", "--wait-pid", &std::process::id().to_string(), "--install-dir", dir.trim_end_matches(['\\', '/'])])
        .current_dir(installer.parent().unwrap_or(Path::new(".")))
        .spawn()
        .map(|_| ())
}

/// Ссылки из ответов сервера открываются только если это обычные http(s).
pub fn is_safe_web_url(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| u.scheme() == "https" || u.scheme() == "http")
}
