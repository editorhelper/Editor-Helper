//! Только последний опубликованный Stable: универсальный установщик
//! `EditorHelper_Setup.exe` из него, SHA-256 и доверенная EHUPD1-подпись. Архив
//! исходников/старый неполный релиз не подменяют установщик. Бот отправляет файл без
//! подписи под ним — только сам установщик.
use super::{
    bot_api::{BotApi, MAX_BOT_UPLOAD_BYTES},
    theme::{escape, Theme},
};
use crate::{
    api::rollout::{Offer, RolloutState},
    config::ServerConfig,
};
use eh_shared::{
    update_signature::{self, VerifyResult},
    SemVer,
};
use super::i18n::{tr, Lang};
use futures_util::StreamExt;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex, Semaphore};

const MAX_INSTALLER_BYTES: u64 = 1024 * 1024 * 1024;
const FRESH_FOR: Duration = Duration::from_secs(120);
const UNAVAILABLE: &str = "Стабильный установщик пока недоступен";

#[derive(Clone, Debug, Deserialize)]
struct Asset {
    id: u64,
    name: String,
    size: u64,
    #[serde(default)]
    state: String,
}
#[derive(Clone, Debug, Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<Asset>,
}
/// Что бот отправляет: универсальный установщик (сам ставит последнюю версию).
const INSTALLER_NAME: &str = "EditorHelper_Setup.exe";

#[derive(Clone)]
pub struct Prepared {
    pub name: String,
    pub version: String,
    pub sha256: String,
    pub size: u64,
    pub path: PathBuf,
    pub url: String,
}
#[derive(Default)]
struct Cache {
    at: Option<Instant>,
    latest: Option<Release>,
    verified: Option<(u64, String)>,
    file_id: Option<(String, String)>,
}

pub struct StableInstallerService {
    config: Arc<ServerConfig>,
    http: reqwest::Client,
    cache: Mutex<Cache>,
    gate: Arc<Semaphore>,
    trusted: Vec<String>,
}

pub(super) fn repository(value: &str) -> Option<String> {
    let value = value.trim().trim_end_matches('/').trim_start_matches("https://github.com/");
    let parts: Vec<_> = value.split('/').collect();
    (parts.len() == 2 && parts.iter().all(|p| !p.is_empty() && *p != "." && *p != ".." && p.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))))
        .then(|| value.to_string())
}
fn latest(releases: Vec<Release>) -> Option<Release> {
    // Сначала выбрать последнюю stable-версию, затем проверять её комплектность.
    // Неполный новый Stable не позволяет молча выдать предыдущий установщик.
    releases
        .into_iter()
        .filter(|r| {
            !r.draft
                && !r.prerelease
                && r.published_at.as_ref().is_some_and(|s| chrono::DateTime::parse_from_rfc3339(s).is_ok())
                && SemVer::parse(&r.tag_name).is_some_and(|v| !v.is_pre_release() && (r.tag_name == v.to_string() || r.tag_name == format!("v{v}")))
        })
        .max_by(|a, b| SemVer::compare_str(Some(&a.tag_name), Some(&b.tag_name)))
}
fn exact_asset<'a>(r: &'a Release, name: &str) -> Result<&'a Asset, String> {
    let matches: Vec<_> = r.assets.iter().filter(|a| a.name == name && a.state == "uploaded" && a.size > 0).collect();
    if matches.len() != 1 {
        return Err(UNAVAILABLE.into());
    }
    Ok(matches[0])
}
fn checksum(text: &str, name: &str) -> Result<String, String> {
    let parts: Vec<_> = text.split_whitespace().collect();
    if parts.is_empty()
        || parts[0].len() != 64
        || !parts[0].bytes().all(|b| b.is_ascii_hexdigit())
        || (parts.len() > 1 && parts[1].trim_start_matches('*') != name)
        || parts.len() > 2
    {
        return Err("Контрольная сумма установщика недействительна".into());
    }
    Ok(parts[0].to_ascii_lowercase())
}

impl StableInstallerService {
    pub fn new(config: Arc<ServerConfig>) -> Arc<Self> {
        Arc::new(Self {
            config,
            http: reqwest::Client::builder().connect_timeout(Duration::from_secs(15)).timeout(Duration::from_secs(600)).build().expect("release HTTP"),
            cache: Mutex::new(Cache::default()),
            gate: Arc::new(Semaphore::new(2)),
            trusted: update_signature::TRUSTED_UPDATE_KEYS.iter().map(|s| s.to_string()).collect(),
        })
    }
    fn request(&self, url: &str) -> reqwest::RequestBuilder {
        self.request_as(url, "application/vnd.github+json")
    }
    /// Ровно один Accept: `header()` у reqwest добавляет, а не заменяет, и с двумя
    /// заголовками GitHub отдаёт JSON-описание файла вместо его содержимого.
    fn request_as(&self, url: &str, accept: &str) -> reqwest::RequestBuilder {
        self.http.get(url).header("User-Agent", "EditorHelper-Stable-Installer").header("Accept", accept)
    }
    async fn list(&self, repo: &str) -> Result<Option<Release>, String> {
        let mut all = Vec::new();
        for page in 1..=10 {
            let r = self
                .request(&format!("{}/repos/{repo}/releases?per_page=100&page={page}", self.config.github_api_base.trim_end_matches('/')))
                .send()
                .await
                .map_err(|_| "GitHub временно недоступен".to_string())?;
            if !r.status().is_success() {
                return Err("Не удалось получить список Stable в GitHub".into());
            }
            let rows: Vec<Release> = r.json().await.map_err(|_| "Неверный ответ GitHub".to_string())?;
            let done = rows.len() < 100;
            all.extend(rows);
            if done {
                return Ok(latest(all));
            }
        }
        Err("Слишком много релизов: выбор последней версии не подтверждён".into())
    }
    fn asset_url(&self, repo: &str, asset: &Asset) -> String {
        format!("{}/repos/{repo}/releases/assets/{}", self.config.github_api_base.trim_end_matches('/'), asset.id)
    }
    async fn sidecar(&self, repo: &str, a: &Asset) -> Result<String, String> {
        if a.size > 8192 {
            return Err("Некорректный размер метаданных подписи".into());
        }
        let r = self
            .request_as(&self.asset_url(repo, a), "application/octet-stream")
            .send()
            .await
            .map_err(|_| "Не удалось получить метаданные".to_string())?;
        if !r.status().is_success() {
            return Err("Метаданные установщика недоступны".into());
        }
        let mut bytes = Vec::new();
        let mut stream = r.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| "Не удалось прочитать метаданные".to_string())?;
            if bytes.len() + chunk.len() > 8192 {
                return Err("Метаданные слишком велики".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        String::from_utf8(bytes).map_err(|_| "Неверная кодировка метаданных".into())
    }
    async fn allowed(&self, tag: &str) -> Result<(), String> {
        let path = self.config.data_dir.join("update-policy.json");
        let state = match tokio::fs::read_to_string(path).await {
            Ok(s) => crate::json_ci::from_str_ci::<RolloutState>(&s).map_err(|_| "Политика Stable недоступна".to_string())?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => RolloutState::default(),
            Err(_) => return Err("Политика Stable недоступна".into()),
        };
        if !Offer::for_user(&state, "stable", 0).allows(tag) {
            return Err(UNAVAILABLE.into());
        }
        Ok(())
    }
    pub async fn prepare(&self) -> Result<Prepared, String> {
        let repo = repository(&self.config.stable_repository).ok_or_else(|| UNAVAILABLE.to_string())?;
        let mut cache = self.cache.lock().await;
        if !cache.at.is_some_and(|t| t.elapsed() < FRESH_FOR) {
            cache.latest = self.list(&repo).await?;
            cache.at = Some(Instant::now());
            cache.verified = None;
        }
        let r = cache.latest.clone().ok_or_else(|| UNAVAILABLE.to_string())?;
        self.allowed(&r.tag_name).await?;
        let version = SemVer::parse(&r.tag_name).ok_or_else(|| UNAVAILABLE.to_string())?.to_string();
        let name = INSTALLER_NAME.to_string();
        let exe = exact_asset(&r, &name)?;
        if exe.size > MAX_INSTALLER_BYTES {
            return Err("Установщик превышает безопасный лимит проверки на сервере".into());
        }
        let sum = exact_asset(&r, &format!("{name}.sha256"))?;
        let sig = exact_asset(&r, &format!("{name}.sig"))?;
        let hash = if let Some((_, h)) = cache.verified.as_ref().filter(|(id, _)| *id == exe.id) {
            h.clone()
        } else {
            let hash = checksum(&self.sidecar(&repo, sum).await?, &name)?;
            let signature = self.sidecar(&repo, sig).await?;
            if update_signature::verify(self.trusted.iter().map(String::as_str), signature.trim(), &version, &hash, &name) != VerifyResult::Valid {
                return Err("Подпись Stable-установщика не подтверждена".into());
            }
            cache.verified = Some((exe.id, hash.clone()));
            hash
        };
        let dir = self.config.data_dir.join("release-cache");
        tokio::fs::create_dir_all(&dir).await.map_err(|_| "Кэш установщика недоступен".to_string())?;
        let path = dir.join(format!("EditorHelper_Setup-{version}.exe"));
        let p = path.clone();
        let expected = hash.clone();
        let size = exe.size;
        let valid =
            tokio::task::spawn_blocking(move || p.metadata().is_ok_and(|m| m.len() == size) && file_hash(&p).is_some_and(|(s, h)| s == size && h == expected))
                .await
                .unwrap_or(false);
        if !valid {
            let part = path.with_extension("exe.part");
            let downloaded = self.download(&repo, exe, &part, &hash).await;
            if downloaded.is_err() {
                let _ = tokio::fs::remove_file(&part).await;
            }
            downloaded?;
            if path.exists() {
                tokio::fs::remove_file(&path).await.map_err(|_| "Кэш занят".to_string())?;
            }
            tokio::fs::rename(&part, &path).await.map_err(|_| "Не удалось сохранить установщик".to_string())?;
        }
        // Только рабочий кэш, не recovery archive: сохраняются максимум два EXE.
        let d = dir.clone();
        let current = path.clone();
        let _ = tokio::task::spawn_blocking(move || trim_cache(&d, &current)).await;
        Ok(Prepared {
            name: name.clone(),
            version,
            sha256: hash,
            size: exe.size,
            path,
            url: format!("https://github.com/{repo}/releases/download/{}/{name}", r.tag_name),
        })
    }
    pub async fn invalidate(&self) {
        self.cache.lock().await.at = None;
    }
    async fn download(&self, repo: &str, a: &Asset, path: &Path, expected: &str) -> Result<(), String> {
        let r = self
            .request_as(&self.asset_url(repo, a), "application/octet-stream")
            .send()
            .await
            .map_err(|_| "Не удалось скачать Stable".to_string())?;
        if !r.status().is_success() {
            return Err("Файл Stable недоступен в GitHub".into());
        }
        let mut f = tokio::fs::File::create(path).await.map_err(|_| "Недостаточно места для установщика".to_string())?;
        let mut stream = r.bytes_stream();
        let mut count = 0;
        let mut hash = Sha256::new();
        let mut prefix = Vec::new();
        while let Some(chunk) = stream.next().await {
            let bytes = chunk.map_err(|_| "Загрузка установщика прервалась".to_string())?;
            count += bytes.len() as u64;
            if count > a.size || count > MAX_INSTALLER_BYTES {
                return Err("Размер установщика не совпал с релизом".into());
            }
            if prefix.len() < 2 {
                prefix.extend(bytes.iter().copied().take(2 - prefix.len()));
            }
            hash.update(&bytes);
            f.write_all(&bytes).await.map_err(|_| "Не удалось сохранить установщик".to_string())?;
        }
        f.sync_all().await.map_err(|_| "Не удалось сохранить установщик".to_string())?;
        if count != a.size || hex::encode(hash.finalize()) != expected || prefix != b"MZ" {
            return Err("SHA-256/формат установщика не прошёл проверку".into());
        }
        Ok(())
    }
    pub async fn deliver(&self, bot: &BotApi, theme: &Theme, chat: &str) {
        self.deliver_inner(bot,theme,chat,None,Lang::Ru).await;
    }
    pub async fn deliver_for_user(&self,bot:&BotApi,theme:&Theme,chat:&str,identity:Arc<crate::auth::identity::IdentityStore>,telegram_id:i64,l:Lang) {
        self.deliver_inner(bot,theme,chat,Some((identity,telegram_id)),l).await;
    }
    async fn permitted(access:&Option<(Arc<crate::auth::identity::IdentityStore>,i64)>)->bool {
        match access {
            None=>true,
            Some((s,id))=> { let id=*id;s.run(move|s|s.access_for_telegram(id)).await.is_ok_and(|a|a.status==crate::auth::access::UserStatus::Active) }
        }
    }
    async fn restriction(bot:&BotApi,theme:&Theme,chat:&str,l:Lang) {
        let kb=Theme::keyboard(vec![vec![theme.url_button("support",tr(l, "Техническая поддержка"),eh_shared::links::SUPPORT_URL)]]);
        let _=bot.send_message(chat,tr(l, crate::auth::access::RESTRICTED),Some(kb)).await;
    }
    async fn deliver_inner(&self, bot: &BotApi, theme: &Theme, chat: &str,access:Option<(Arc<crate::auth::identity::IdentityStore>,i64)>,l:Lang) {
        if !Self::permitted(&access).await { Self::restriction(bot,theme,chat,l).await; return; }
        let Ok(_permit) = self.gate.clone().try_acquire_owned() else {
            let _ = bot.send_message(chat, tr(l, "Проверка установщика уже выполняется. Повторите чуть позже."), None).await;
            return;
        };
        let prepared = match self.prepare().await {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!("Stable installer: {}", eh_shared::diagnostics::sanitize(&e));
                // Подробность — по-русски из проверки; на английском только итог (подробность в журнале)
                let text = match l {
                    Lang::Ru if e != UNAVAILABLE => format!("{UNAVAILABLE}. {e}"),
                    _ => tr(l, UNAVAILABLE).to_string(),
                };
                let _ = bot.send_message(chat, &text, None).await;
                return;
            }
        };
        if !Self::permitted(&access).await { Self::restriction(bot,theme,chat,l).await; return; }
        if can_upload(prepared.size) {
            let cached_id = self.cache.lock().await.file_id.clone().filter(|(hash, _)| hash == &prepared.sha256).map(|(_, id)| id);
            let sent = match cached_id {
                Some(id) => bot.send_document_reference(chat, &id, "").await,
                None => match tokio::fs::read(&prepared.path).await {
                    Ok(bytes) => {
                        if !Self::permitted(&access).await { Self::restriction(bot,theme,chat,l).await;return; }
                        bot.send_document(chat, &prepared.name, bytes, None).await
                    },
                    Err(_) => {
                        self.fallback(bot, theme, chat, &prepared,&access,l).await;
                        return;
                    }
                },
            };
            if let Ok(message) = sent {
                if let Some(doc) = message.document {
                    self.cache.lock().await.file_id = Some((prepared.sha256.clone(), doc.file_id));
                }
                return;
            }
        }
        self.fallback(bot, theme, chat, &prepared,&access,l).await;
    }
    async fn fallback(&self, bot: &BotApi, theme: &Theme, chat: &str, p: &Prepared,access:&Option<(Arc<crate::auth::identity::IdentityStore>,i64)>,l:Lang) {
        if !Self::permitted(access).await { Self::restriction(bot,theme,chat,l).await;return; }
        let html = format!(
            "<b>Editor Helper {}</b>\n\n{}\n\nSHA-256: <code>{}</code>",
            escape(&p.version),
            tr(l, "Telegram не принял документ или файл превышает лимит Bot API. Скачайте проверенный установщик из GitHub Releases."),
            p.sha256
        );
        let keyboard = Theme::keyboard(vec![vec![theme.url_button("download", tr(l, "Скачать установщик из GitHub"), &p.url)]]);
        let _ = bot.send_html(chat, &html, Some(keyboard), None, None).await;
    }
}
fn can_upload(size: u64) -> bool {
    size <= (MAX_BOT_UPLOAD_BYTES as u64).min(50_000_000)
}
fn file_hash(path: &Path) -> Option<(u64, String)> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let mut hash = Sha256::new();
    let mut size = 0;
    let mut buf = [0u8; 65536];
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        size += n as u64;
    }
    Some((size, hex::encode(hash.finalize())))
}
fn trim_cache(dir: &Path, current: &Path) {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            e.file_type().is_ok_and(|t| t.is_file())
                && { let n = e.file_name().to_string_lossy().into_owned(); n.starts_with("EditorHelper-Setup-") || n.starts_with("EditorHelper_Setup-") }
                && e.path().extension().is_some_and(|e| e == "exe")
        })
        .filter(|e| e.path() != current)
        .collect();
    files.sort_by_key(|e| std::cmp::Reverse(e.metadata().and_then(|m| m.modified()).ok()));
    for old in files.into_iter().skip(1) {
        let _ = std::fs::remove_file(old.path());
    }
}
