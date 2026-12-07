//! Telegram-бот (перенос TelegramBotService.cs): подтверждение входа с проверкой
//! подписки на канал, «Мои устройства», команды владельца (роли, бета, пользователи,
//! журнал) и учёт документов, отправленных в канал. Тексты и кнопки те же, что раньше.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use super::bot_api::{BotApi, TelegramError, TgCallbackQuery, TgMessage, TgUpdate, TgUser};
use super::i18n::{tr, trf, Lang};
use super::theme::{escape, quote, Theme};
use crate::auth::identity::IdentityStore;
use crate::auth::models::*;
use crate::config::ServerConfig;
use crate::storage::{CatalogRepository, DiscoveredDocument};
use crate::time::NetDate;

#[derive(Clone, Debug)]
pub struct PendingAction {
    pub actor_user_id: i64,
    pub actor_telegram_id: i64,
    pub target_id: i64,
    pub action: String,
    pub value: String,
    pub expires_at: DateTime<Utc>,
}

/// Подтверждения опасных операций действуют 2 минуты и только для своего автора.
#[derive(Default)]
pub struct Confirmations(Mutex<HashMap<String, PendingAction>>);

impl Confirmations {
    pub fn add(&self, ticket: String, action: PendingAction) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).insert(ticket, action);
    }
    pub fn try_consume(&self, ticket: &str, telegram_id: i64) -> Option<PendingAction> {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let current = map.get(ticket)?;
        if current.actor_telegram_id != telegram_id || current.expires_at < Utc::now() {
            return None;
        }
        map.remove(ticket)
    }
    pub fn try_cancel(&self, ticket: &str, telegram_id: i64) -> bool {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(ticket) {
            Some(c) if c.actor_telegram_id == telegram_id => map.remove(ticket).is_some(),
            _ => false,
        }
    }
}

pub struct BotService {
    config: Arc<ServerConfig>,
    identity: Arc<IdentityStore>,
    catalog: Arc<CatalogRepository>,
    bot: Arc<BotApi>,
    pending: Confirmations,
    files_post: std::sync::Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    theme: Arc<Theme>,
    downloads: Arc<super::releases::StableInstallerService>,
    diagnostics: std::sync::OnceLock<Arc<crate::diagnostics::Diagnostics>>,
    /// Выбранные языки (Telegram ID → язык): кэш таблицы bot_languages
    langs: Mutex<HashMap<i64, Lang>>,
    /// Технические работы (общее с API состояние; задаётся при запуске).
    maintenance: std::sync::OnceLock<Arc<crate::maintenance::Maintenance>>,
    /// Когда человеку последний раз отвечали «идут работы» (чтобы не засыпать сообщениями).
    maintenance_replies: Mutex<HashMap<i64, std::time::Instant>>,
    /// Черновики рассылки владельца: ждём текст или подтверждение.
    drafts: Mutex<HashMap<i64, Draft>>,
    /// Идёт рассылка: вторая параллельно не начинается.
    broadcasting: Arc<std::sync::atomic::AtomicBool>,
}

/// Черновик рассылки. Сообщение не хранится: при отправке оно копируется (copyMessage) из
/// чата владельца — так сохраняются форматирование, картинки и подпись.
#[derive(Clone)]
enum Draft {
    Awaiting { until: std::time::Instant },
    Ready { chat: i64, message_id: i64, token: String, until: std::time::Instant },
}

const DRAFT_MINUTES: u64 = 15;
/// Не чаще одного ответа «идут работы» одному человеку за это время.
const MAINTENANCE_REPLY_SECONDS: u64 = 20;

/// Что рассылать: копию сообщения владельца или готовый HTML-текст.
#[derive(Clone)]
pub enum BroadcastPayload {
    Copy { from_chat: i64, message_id: i64 },
    Html(String),
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct BroadcastReport {
    pub total: usize,
    pub delivered: usize,
    pub failed: usize,
    /// Из не доставленных: заблокировали бота или удалили аккаунт.
    pub unreachable: usize,
}

/// Отправка по очереди с паузой (лимит Telegram — около 30 сообщений в секунду всем
/// чатам). 429 — ждать сколько сказано и повторить; 403 / «чат не найден» — человек
/// недоступен, больше ему не пишем до его сообщения; прочие ошибки — один повтор.
pub async fn deliver(bot: &BotApi, identity: &IdentityStore, recipients: &[i64], payload: &BroadcastPayload, pause: Duration) -> BroadcastReport {
    let mut report = BroadcastReport { total: recipients.len(), ..Default::default() };
    for (i, chat) in recipients.iter().enumerate() {
        if i > 0 {
            tokio::time::sleep(pause).await;
        }
        let body = match payload {
            BroadcastPayload::Copy { from_chat, message_id } => ("copyMessage", json!({ "chat_id": chat, "from_chat_id": from_chat, "message_id": message_id })),
            BroadcastPayload::Html(html) => ("sendMessage", json!({ "chat_id": chat, "text": html, "parse_mode": "HTML", "link_preview_options": { "is_disabled": true } })),
        };
        let mut attempt = 0;
        loop {
            attempt += 1;
            match bot.call_json(body.0, body.1.clone()).await {
                Ok(_) => {
                    report.delivered += 1;
                    break;
                }
                Err(e) => {
                    let text = e.0.to_lowercase();
                    if text.contains("http 429") && attempt <= 3 {
                        let wait = text.split("retry after").nth(1).and_then(|t| t.trim().split(|c: char| !c.is_ascii_digit()).next()?.parse::<u64>().ok()).unwrap_or(3);
                        tokio::time::sleep(Duration::from_millis(wait.min(60) * 1000 + 500)).await;
                        continue;
                    }
                    let gone = text.contains("http 403") || text.contains("bot was blocked") || text.contains("chat not found") || text.contains("user is deactivated");
                    if gone {
                        report.failed += 1;
                        report.unreachable += 1;
                        let (tg, reason) = (*chat, if text.contains("http 403") { "blocked" } else { "not_found" });
                        let _ = identity.mark_bot_unreachable(tg, reason);
                        break;
                    }
                    if attempt < 2 && !text.contains("http 400") {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        continue;
                    }
                    tracing::warn!("Broadcast message not delivered: {}", e.0);
                    report.failed += 1;
                    break;
                }
            }
        }
    }
    report
}

/// Личный чат с ботом. Тип отсутствует только у старых фейков в тестах — тогда это
/// личный чат пользователя (id чата совпадает с положительным id человека).
fn is_private(chat: &crate::telegram::bot_api::TgChat) -> bool {
    chat.kind == "private" || (chat.kind.is_empty() && chat.id > 0)
}

fn button(text: &str, data: &str) -> Value {
    json!({ "text": text, "callback_data": data })
}

/// Роль словами, без пометок: для оформленных экранов.
fn role_name(u: &AuthUser, l: Lang) -> &'static str {
    if u.role == UserRole::Owner {
        tr(l, "владелец")
    } else if u.is_beta_tester {
        tr(l, "бета-тестер")
    } else {
        tr(l, "пользователь")
    }
}

fn role_label(u: &AuthUser) -> &'static str {
    if u.role == UserRole::Owner {
        "Owner ⭐"
    } else if u.is_beta_tester {
        "Бета 🧪"
    } else {
        "User"
    }
}

fn device_label(r: &TelegramStartResult, l: Lang) -> String {
    r.device_label.as_deref().filter(|x| !x.trim().is_empty()).unwrap_or(tr(l, "не указано")).to_string()
}

/// Что можно пронести через выбор языка в данных кнопки (до 64 байт): запрос входа
/// (32 hex) или метка поддержки.
fn is_start_payload(p: &str) -> bool {
    p.len() <= 48 && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// requestId — 32 hex-символа (как Guid в формате N). Дефисы допускаются.
fn is_request_id(value: &str) -> bool {
    let v = value.replace('-', "");
    v.len() == 32 && v.chars().all(|c| c.is_ascii_hexdigit())
}

enum Subscription {
    NotRequired,
    Subscribed,
    NotSubscribed,
    Unavailable,
}

impl BotService {
    pub fn new(config: Arc<ServerConfig>, identity: Arc<IdentityStore>, catalog: Arc<CatalogRepository>, bot: Arc<BotApi>) -> Arc<BotService> {
        let downloads = super::releases::StableInstallerService::new(config.clone());
        Self::new_with_downloads(config, identity, catalog, bot, downloads)
    }

    pub fn new_with_downloads(
        config: Arc<ServerConfig>,
        identity: Arc<IdentityStore>,
        catalog: Arc<CatalogRepository>,
        bot: Arc<BotApi>,
        downloads: Arc<super::releases::StableInstallerService>,
    ) -> Arc<BotService> {
        let theme = Arc::new(Theme::load(config.emoji_file.as_deref(), &config.custom_emoji));
        Arc::new(BotService {
            config,
            identity,
            catalog,
            bot,
            pending: Confirmations::default(),
            files_post: std::sync::Mutex::new(None),
            theme,
            downloads,
            diagnostics: std::sync::OnceLock::new(),
            langs: Mutex::new(HashMap::new()),
            maintenance: std::sync::OnceLock::new(),
            maintenance_replies: Mutex::new(HashMap::new()),
            drafts: Mutex::new(HashMap::new()),
            broadcasting: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        })
    }

    pub fn set_diagnostics(&self, diagnostics: Arc<crate::diagnostics::Diagnostics>) {
        let _ = self.diagnostics.set(diagnostics);
    }

    pub fn set_maintenance(&self, maintenance: Arc<crate::maintenance::Maintenance>) {
        let _ = self.maintenance.set(maintenance);
    }

    fn maintenance_state(&self) -> Option<crate::maintenance::MaintenanceState> {
        self.maintenance.get().map(|m| m.get()).filter(|s| s.active)
    }

    /// Владелец — по базе (роль Owner) или по настройке OWNER_TELEGRAM_ID.
    async fn is_owner(&self, telegram_id: i64) -> bool {
        if self.config.owner_telegram_id == Some(telegram_id) {
            return true;
        }
        self.self_user(telegram_id).await.is_some_and(|u| u.role == UserRole::Owner)
    }

    fn maintenance_html(&self, state: &crate::maintenance::MaintenanceState, l: Lang) -> String {
        // свой текст владельца — как есть; стандартный — на языке человека
        let text = match state.message.as_deref().filter(|m| !m.trim().is_empty()) {
            Some(m) => escape(m),
            None => tr(l, crate::maintenance::DEFAULT_MESSAGE).to_string(),
        };
        format!("🔧 <b>{}</b>\n\n{text}", tr(l, "Технические работы"))
    }

    /// Идут работы, а пишет не владелец: ответить (не чаще раза в 20 с) и ничего не делать.
    async fn maintenance_gate(&self, telegram_id: i64, chat: &str, callback_id: Option<&str>) -> bool {
        let Some(state) = self.maintenance_state() else { return false };
        if self.is_owner(telegram_id).await {
            return false;
        }
        let l = self.lang(telegram_id).await;
        if let Some(id) = callback_id {
            self.answer(id, Some(tr(l, "Идут технические работы."))).await;
        }
        let reply = {
            let mut map = self.maintenance_replies.lock().unwrap_or_else(|e| e.into_inner());
            let now = std::time::Instant::now();
            map.retain(|_, at| now.duration_since(*at) < Duration::from_secs(MAINTENANCE_REPLY_SECONDS));
            map.insert(telegram_id, now).is_none()
        };
        if reply {
            self.send_html(chat, &self.maintenance_html(&state, l), None).await;
        }
        true
    }

    async fn db<R, F>(&self, f: F) -> anyhow::Result<R>
    where
        R: Send + 'static,
        F: FnOnce(&IdentityStore) -> anyhow::Result<R> + Send + 'static,
    {
        self.identity.run(f).await
    }

    /// Текст без разметки: экранируется, цветные пометки становятся значками набора.
    async fn send(&self, chat: &str, text: &str, markup: Option<Value>) {
        let html = self.theme.plain(text);
        self.send_html(chat, &html, markup).await;
    }

    /// Экран меню: перерисовывает сообщение с нажатой кнопкой (или шлёт новое).
    async fn screen(&self, chat: &str, html: &str, markup: Option<Value>) {
        let Ok(chat_id) = chat.parse::<i64>() else { return };
        if let Err(e) = super::theme::screen(&self.bot, &self.theme, chat_id, html, markup).await {
            tracing::warn!("Telegram screen failed: {e}");
        }
    }

    /// Профиль бота: команды и описание (видно в пустом чате до «Запустить») — на русском по
    /// умолчанию и на английском для Telegram на английском (language_code).
    async fn setup_profile(&self) {
        for (l, code) in [(Lang::Ru, None), (Lang::En, Some("en"))] {
            let commands = json!([
                { "command": "start", "description": tr(l, "Главное меню") },
                { "command": "support", "description": tr(l, "Техническая поддержка") },
                { "command": "devices", "description": tr(l, "Мои устройства") },
                { "command": "settings", "description": tr(l, "Настройки и язык") }
            ]);
            let with_code = |mut v: Value| {
                if let Some(code) = code {
                    v["language_code"] = json!(code);
                }
                v
            };
            let calls = [
                ("setMyCommands", with_code(json!({ "commands": commands }))),
                ("setMyShortDescription", with_code(json!({ "short_description": tr(l, "Вход в Editor Helper, устройства и техническая поддержка.") }))),
                (
                    "setMyDescription",
                    with_code(json!({ "description": tr(l, "Editor Helper — плагины, скрипты и программы для монтажа в одном приложении.\n\nЗдесь подтверждается вход в приложение, видно привязанное устройство и работает техническая поддержка.\n\nНажмите «Запустить», чтобы открыть меню.") })),
                ),
            ];
            for (method, payload) in calls {
                if let Err(e) = self.bot.call_json(method, payload).await {
                    tracing::warn!("Telegram {method}: {}", e.0);
                }
            }
            // у владельца в меню ещё служебные команды
            if let (Some(owner), None) = (self.config.owner_telegram_id, code) {
                let mut own = commands.as_array().cloned().unwrap_or_default();
                own.push(json!({ "command": "maintenance", "description": "Технические работы: on / off" }));
                own.push(json!({ "command": "broadcast", "description": "Рассылка всем пользователям" }));
                let _ = self.bot.call_json("setMyCommands", json!({ "commands": own, "scope": { "type": "chat", "chat_id": owner } })).await;
            }
        }
    }

    fn download_url(&self) -> Option<String> {
        self.config
            .download_url
            .clone()
            .or_else(|| super::releases::repository(&self.config.stable_repository).map(|repo| format!("https://github.com/{repo}/releases/latest")))
    }

    async fn send_html(&self, chat: &str, html: &str, markup: Option<Value>) {
        let markup = markup.map(|m| self.theme.restyle(&m));
        let Ok(chat_id) = chat.parse::<i64>() else { return };
        if let Err(e) = super::theme::send(&self.bot, &self.theme, chat_id, html, markup, None, None).await {
            tracing::warn!("Telegram sendMessage failed: {e}");
        }
    }

    async fn answer(&self, id: &str, text: Option<&str>) {
        let _ = self.bot.answer_callback_query(id, text).await;
    }

    /// Запуск с повторами (сбой сети при старте не выключает бота до перезапуска).
    pub async fn run(self: Arc<Self>) {
        if !self.bot.has_token() {
            tracing::info!("Telegram bot is not configured; login, admin and discovery handlers are disabled.");
            return;
        }
        // Второй экземпляр с тем же токеном (проверочный) не должен забирать обновления у основного:
        // getUpdates у бота один на всех, кто первым прочитал — тот и получил код входа
        if !self.config.use_polling {
            tracing::info!("TELEGRAM_USE_POLLING=false: the bot does not read updates (login and channel handlers are off).");
            return;
        }
        let mut delay = Duration::from_secs(5);
        let me = loop {
            match self.start_check().await {
                Ok(me) => break me,
                Err(e) => tracing::error!(
                    "Telegram bot startup failed: {}. Check TELEGRAM_BOT_TOKEN (401 Unauthorized = token revoked or wrong, 404 Not Found = token value is corrupted), TELEGRAM_CHANNEL_ID and bot admin rights in the channel. The token itself is not logged. Next attempt in {delay:?}.",
                    e.0
                ),
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(300));
        };
        let mut offset = self.load_offset().await;
        tracing::info!("Single Telegram bot @{} is running login, admin and catalog handlers.", me.username.clone().unwrap_or_default());
        self.setup_profile().await;

        loop {
            match self.bot.get_updates(offset, self.config.poll_timeout_seconds.min(20), &["message", "callback_query", "channel_post"]).await {
                Ok(updates) => {
                    if let Some(d) = self.diagnostics.get() {
                        d.poll_ok();
                    }
                    let any = !updates.is_empty();
                    for update in updates {
                        offset = offset.max(update.update_id + 1);
                        self.handle_update(&update).await;
                    }
                    if any && self.config.telegram_channel.is_some() {
                        self.save_offset(offset).await;
                    }
                }
                Err(e) => {
                    if let Some(d) = self.diagnostics.get() {
                        d.poll_failed();
                    }
                    tracing::warn!("Telegram polling failed: {}", e.0);
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        }
    }

    async fn start_check(&self) -> Result<TgUser, TelegramError> {
        let me = self.bot.get_me().await?;
        if let Some(channel) = &self.config.telegram_channel {
            let chat = self.bot.get_chat(channel).await?;
            let member = self.bot.get_chat_member(channel, me.id).await?;
            if !member.is_some_and(|m| m.is_admin()) {
                return Err(TelegramError(format!(
                    "Bot @{} needs administrator rights in channel {}. Open the channel in Telegram → Manage Channel → Administrators → add the bot as admin.",
                    me.username.clone().unwrap_or_default(),
                    chat.title.unwrap_or_else(|| channel.clone())
                )));
            }
            tracing::info!("Single Telegram bot is configured for channel discovery: {channel}");
        }
        Ok(me)
    }

    pub async fn handle_update(&self, update: &TgUpdate) {
        if update.channel_post.is_some() {
            self.handle_channel_post(update).await;
            return;
        }
        if let Some(m) = &update.message {
            let (Some(sender), Some(chat)) = (&m.from, &m.chat) else { return };
            // Вход, профили и управление — только в личном чате: в группе ответ с
            // данными пользователя увидели бы все её участники. В группе — только поддержка.
            if !is_private(chat) {
                return;
            }
            // написал сам — значит, бот снова может ему писать
            let tg = sender.id;
            let _ = self.db(move |s| s.clear_bot_unreachable(tg)).await;
            if self.restricted_user(sender.id, &chat.id.to_string()).await {
                return;
            }
            if self.maintenance_gate(sender.id, &chat.id.to_string(), None).await {
                return;
            }
            self.handle_private(m, sender, chat.id).await;
            return;
        }
        if let Some(cb) = &update.callback_query {
            // Экраны, открытые кнопкой, перерисовывают её сообщение, а не множат новые
            let origin = cb.message.as_ref().and_then(|m| m.chat.as_ref().map(|c| (c.id, m.message_id)));
            super::theme::ORIGIN.scope(origin, self.handle_any_callback(cb)).await;
        }
    }

    async fn handle_any_callback(&self, cb: &TgCallbackQuery) {
        if let (Some(from), Some(chat)) = (cb.from.as_ref(), cb.message.as_ref().and_then(|m| m.chat.as_ref())) {
            if is_private(chat) && self.restricted_user(from.id, &chat.id.to_string()).await {
                self.answer(&cb.id, None).await;
                return;
            }
            if is_private(chat) && self.maintenance_gate(from.id, &chat.id.to_string(), Some(&cb.id)).await {
                return;
            }
        }
        let data = cb.data.as_deref().unwrap_or_default();
        if (data.starts_with("s:") || data.starts_with("a:")) && cb.message.as_ref().and_then(|m| m.chat.as_ref()).is_some_and(is_private) {
            self.answer(&cb.id, None).await;
            let chat = cb.message.as_ref().and_then(|m| m.chat.as_ref()).unwrap().id.to_string();
            let l = match cb.from.as_ref() {
                Some(f) => self.lang(f.id).await,
                None => Lang::default(),
            };
            self.show_support(&chat, l).await;
            return;
        }
        if cb.message.as_ref().and_then(|m| m.chat.as_ref()).is_some_and(is_private) {
            self.handle_callback(cb).await;
        }
    }

    /// Личный чат: команды — всегда команды; остальное — подсказка. Новому человеку
    /// сначала — выбор языка (запрос входа из /start при этом не теряется).
    async fn handle_private(&self, m: &TgMessage, sender: &TgUser, chat_id: i64) {
        let chat = chat_id.to_string();
        let text = m.text.as_deref().map(str::trim).unwrap_or_default();
        let lower = text.to_lowercase();
        let command = |name: &str| lower == name || lower.starts_with(&format!("{name} ")) || lower.starts_with(&format!("{name}@"));
        let payload = text.split_once(' ').map(|x| x.1.trim()).unwrap_or_default();
        let Some(l) = self.lang_of(sender.id).await else {
            // Язык ещё не выбран: сначала выбор, потом то, ради чего пришли
            let keep = if command("/start") && is_start_payload(payload) { payload } else { "" };
            self.show_language_picker(&chat, keep).await;
            return;
        };
        if command("/support")
            || command("/help")
            || command("/cancel")
            || command("/staff")
            || (command("/start") && (payload == "support" || payload.starts_with("sup_")))
        {
            self.show_support(&chat, l).await;
            return;
        }
        if command("/settings") || command("/language") {
            self.show_settings(&chat, l).await;
            return;
        }
        if self.capture_broadcast(m, sender.id, chat_id, text).await {
            return;
        }
        if text.is_empty() {
            // Файл или фото без контекста: в поддержку само не уходит
            let html = format!("{} {}", self.theme.icon("info"), tr(l, "Для отправки файла поддержке откройте прямой чат @editorhelper_support."));
            let kb = Theme::keyboard(vec![vec![self.theme.url_button("support", tr(l, "Техническая поддержка"), eh_shared::links::SUPPORT_URL)]]);
            self.send_html(&chat, &html, Some(kb)).await;
            return;
        }
        self.handle_private_message(&chat, sender, text, l).await;
    }

    // ------------------------------------------------------------ личные сообщения

    async fn handle_private_message(&self, chat: &str, sender: &TgUser, text: &str, l: Lang) {
        let lower = text.to_lowercase();
        if lower.starts_with("/start") {
            let payload = text["/start".len()..].trim();
            if !payload.is_empty() {
                self.handle_login_deep_link(chat, sender, payload, l).await;
                return;
            }
            self.show_main_menu(chat, sender.id, l).await;
            return;
        }
        if lower.starts_with("/devices") {
            self.show_my_devices(chat, sender.id, l).await;
            return;
        }
        let user = match self.authorized_user(sender.id).await {
            Some(u) => Some(u),
            None => self.self_user(sender.id).await,
        };
        let Some(user) = user else {
            self.send_unknown(chat, l).await;
            return;
        };
        // Команды владельца и модераторов (на русском: это служебный интерфейс)
        if lower.starts_with("/find ") {
            if self.has_permission(user.id, "manage_users").await {
                self.show_user(chat, &user, text[6..].trim()).await;
            } else {
                self.send(chat, "Поиск пользователей требует права manage_users.", None).await;
            }
        } else if lower.starts_with("/userinfo") {
            let args = text["/userinfo".len()..].trim();
            let is_self = args.is_empty() || Some(args.trim_start_matches('#').to_string()) == user.telegram_id.map(|t| t.to_string());
            if is_self || self.has_permission(user.id, "manage_users").await {
                self.handle_user_info(chat, &user, args).await;
            } else {
                self.send(chat, "Просмотр чужих профилей требует права manage_users.", None).await;
            }
        } else if lower.starts_with("/role") {
            self.handle_role_command(chat, &user, text["/role".len()..].trim()).await;
        } else if lower.starts_with("/beta ") {
            self.handle_beta_command(chat, &user, text["/beta".len()..].trim()).await;
        } else if (lower == "/maintenance" || lower.starts_with("/maintenance ") || lower.starts_with("/maintenance@")) && user.role == UserRole::Owner {
            let args = text.split_once(' ').map(|x| x.1.trim()).unwrap_or_default();
            self.handle_maintenance_command(chat, &user, args).await;
        } else if (lower == "/broadcast" || lower.starts_with("/broadcast@")) && user.role == UserRole::Owner {
            self.start_broadcast(chat, sender.id).await;
        } else {
            self.send_unknown(chat, l).await;
        }
    }

    /// Непонятное сообщение вне поддержки: не теряется молча, но и в поддержку само не уходит.
    async fn send_unknown(&self, chat: &str, l: Lang) {
        let t = &self.theme;
        let html = format!(
            "{} {}",
            t.icon("info"),
            tr(l, "Команда не распознана.\n\nДля входа откройте Editor Helper и нажмите «Продолжить через Telegram». Если что-то не работает — напишите в поддержку.")
        );
        let kb = Theme::keyboard(vec![
            vec![t.url_button("support", tr(l, "Техническая поддержка"), eh_shared::links::SUPPORT_URL)],
            vec![t.button("menu", tr(l, "Меню"), "menu")],
        ]);
        self.send_html(chat, &html, Some(kb)).await;
    }

    async fn has_permission(&self, user_id: i64, permission: &'static str) -> bool {
        self.db(move |s| s.has_permission(user_id, permission)).await.unwrap_or(false)
    }

    async fn find_user(&self, key: String) -> Option<AuthUser> {
        self.db(move |s| s.find_user(&key)).await.ok().flatten()
    }

    async fn handle_beta_command(&self, chat: &str, actor: &AuthUser, args: &str) {
        if actor.role != UserRole::Owner {
            self.send(chat, "Управление бета-каналом доступно только Owner.", None).await;
            return;
        }
        let parts: Vec<&str> = args.split(' ').filter(|p| !p.is_empty()).collect();
        let parsed = (parts.len() == 2).then(|| parts[0].parse::<i64>().ok()).flatten();
        let Some(telegram_id) = parsed.filter(|_| ["on", "off"].contains(&parts[1].to_lowercase().as_str())) else {
            self.send(chat, "Формат: /beta <Telegram ID> <on|off> — выдать или отозвать доступ к бета-каналу.", None).await;
            return;
        };
        let Some(target) = self.find_user(telegram_id.to_string()).await else {
            self.send(chat, &format!("Пользователь с Telegram ID {telegram_id} не найден. Он должен хотя бы раз войти через Editor Helper."), None).await;
            return;
        };
        let allowed = parts[1].eq_ignore_ascii_case("on");
        let (actor_id, target_id) = (actor.id, target.id);
        let (ok, msg) = self.db(move |s| s.change_beta_access(actor_id, target_id, allowed)).await.unwrap_or((false, "Ошибка сервера.".into()));
        let extra = if ok {
            format!("\n{}: бета-канал {}", target.display_name, if allowed { "включён" } else { "выключен" })
        } else {
            String::new()
        };
        self.send(chat, &format!("{}{msg}{extra}", if ok { "✅ " } else { "⛔ " }), None).await;
        if ok {
            self.show_user(chat, actor, &telegram_id.to_string()).await;
        }
    }

    async fn handle_role_command(&self, chat: &str, actor: &AuthUser, args: &str) {
        if actor.role != UserRole::Owner {
            self.send(chat, "Управление ролями доступно только Owner.", None).await;
            return;
        }
        let parts: Vec<String> = args.split(' ').filter(|p| !p.is_empty()).map(str::to_string).collect();
        if parts.is_empty() {
            self.send(
                chat,
                "Управление ролями:\n/role list — все роли\n/role user <Telegram ID> — роли пользователя\n/role create <имя> — создать роль\n/role delete <имя> — удалить роль\n/role add <Telegram ID> <роль> — выдать роль\n/role remove <Telegram ID> <роль> — снять роль\n/role permissions <роль> — права роли\n/role permissions <роль> add <право> — добавить право\n/role permissions <роль> remove <право> — убрать право",
                None,
            )
            .await;
            return;
        }
        let actor_id = actor.id;
        let mark = |ok: bool| if ok { "✅ " } else { "⛔ " };
        match (parts[0].to_lowercase().as_str(), parts.len()) {
            ("list", _) => self.list_roles(chat).await,
            ("create", 2) => {
                let name = parts[1].clone();
                let (ok, msg, _) = self.db(move |s| s.create_custom_role(actor_id, &name)).await.unwrap_or((false, "Ошибка сервера.".into(), None));
                self.send(chat, &format!("{}{msg}", mark(ok)), None).await;
            }
            ("delete", 2) => {
                let name = parts[1].clone();
                let (ok, msg) = self.db(move |s| s.delete_custom_role(actor_id, &name)).await.unwrap_or((false, "Ошибка сервера.".into()));
                self.send(chat, &format!("{}{msg}", mark(ok)), None).await;
            }
            ("user", 2) if parts[1].parse::<i64>().is_ok() => self.show_user_roles(chat, &parts[1]).await,
            ("add", 3) | ("remove", 3) if parts[1].parse::<i64>().is_ok() => {
                let add = parts[0].eq_ignore_ascii_case("add");
                let Some(target) = self.find_user(parts[1].clone()).await else {
                    let text = if add {
                        format!("Пользователь с Telegram ID {} не найден. Он должен хотя бы раз войти через Editor Helper.", parts[1])
                    } else {
                        format!("Пользователь с Telegram ID {} не найден.", parts[1])
                    };
                    self.send(chat, &text, None).await;
                    return;
                };
                let role = parts[2].clone();
                let target_id = target.id;
                let (ok, msg) = self
                    .db(move |s| if add { s.assign_role(actor_id, target_id, &role) } else { s.unassign_role(actor_id, target_id, &role) })
                    .await
                    .unwrap_or((false, "Ошибка сервера.".into()));
                self.send(chat, &format!("{}{msg}", mark(ok)), None).await;
                if ok {
                    self.show_user_roles(chat, &parts[1]).await;
                }
            }
            ("permissions", n) if n >= 2 => self.handle_role_permissions(chat, actor_id, &parts).await,
            _ => self.send(chat, "Неизвестная подкоманда или неверный формат. Отправьте /role — покажу справку.", None).await,
        }
    }

    async fn handle_role_permissions(&self, chat: &str, actor_id: i64, parts: &[String]) {
        let role_name = parts[1].clone();
        if parts.len() == 2 {
            let name = role_name.clone();
            match self.db(move |s| s.find_custom_role(&name)).await.ok().flatten() {
                None => self.send(chat, &format!("Роль {role_name} не найдена. Создайте её: /role create {role_name}"), None).await,
                Some(role) => {
                    let text = if role.permissions.is_empty() {
                        format!("Роль {}: прав нет. Добавьте: /role permissions {} add <право>", role.name, role.name)
                    } else {
                        format!("Роль {} — права:\n{}", role.name, role.permissions.iter().map(|p| format!("• {p}")).collect::<Vec<_>>().join("\n"))
                    };
                    self.send(chat, &text, None).await;
                }
            }
            return;
        }
        let verb = parts[2].to_lowercase();
        if parts.len() != 4 || (verb != "add" && verb != "remove") {
            self.send(chat, &format!("Формат: /role permissions {role_name} add <право> или /role permissions {role_name} remove <право>"), None).await;
            return;
        }
        let grant = verb == "add";
        let permission = parts[3].clone();
        let (ok, msg) = self.db(move |s| s.change_role_permission(actor_id, &role_name, &permission, grant)).await.unwrap_or((false, "Ошибка сервера.".into()));
        self.send(chat, &format!("{}{msg}", if ok { "✅ " } else { "⛔ " }), None).await;
    }

    async fn list_roles(&self, chat: &str) {
        let custom = self.db(|s| s.list_custom_roles()).await.unwrap_or_default();
        let mut text = String::from("Системные роли:\n• User — обычный доступ\n• Бета 🧪 — User с бета-доступом (включается кнопкой бета)\n• Owner ⭐ — полный доступ (по конфигурации)");
        text.push_str("\n\nПользовательские роли:");
        if custom.is_empty() {
            text.push_str("\n(нет — создайте: /role create <имя>)");
        } else {
            for r in custom {
                let perms = if r.permissions.is_empty() { "без прав".to_string() } else { format!("{} прав", r.permissions.len()) };
                text.push_str(&format!("\n• {} — {perms}", r.name));
            }
        }
        self.send(chat, &text, None).await;
    }

    async fn show_user_roles(&self, chat: &str, key: &str) {
        let Some(target) = self.find_user(key.to_string()).await else {
            self.send(chat, "Пользователь не найден. Он должен хотя бы раз войти через Editor Helper.", None).await;
            return;
        };
        let tid = target.id;
        let roles = self.db(move |s| s.get_user_roles(tid)).await.unwrap_or_default();
        let mut text = format!(
            "{} (ID: {}, Telegram: {})\nСистемная роль: {}",
            target.display_name,
            target.id,
            target.telegram_id.map(|t| t.to_string()).unwrap_or_else(|| "не привязан".into()),
            role_label(&target)
        );
        text.push_str("\nПользовательские роли:");
        text.push_str(&if roles.is_empty() {
            "\n(нет)".to_string()
        } else {
            format!("\n{}", roles.iter().map(|r| format!("• {}", r.name)).collect::<Vec<_>>().join("\n"))
        });
        self.send(chat, &text, None).await;
    }

    async fn handle_user_info(&self, chat: &str, actor: &AuthUser, args: &str) {
        if args.is_empty() {
            self.show_user(chat, actor, &actor.id.to_string()).await;
            return;
        }
        let Some(id) = args.parse::<i64>().ok().or_else(|| args.trim_start_matches('#').parse().ok()) else {
            self.send(chat, "Формат: /userinfo <Telegram ID> или /userinfo без аргумента — ваш профиль.", None).await;
            return;
        };
        self.show_user(chat, actor, &id.to_string()).await;
    }

    // ------------------------------------------------------------ вход

    async fn handle_login_deep_link(&self, chat: &str, sender: &TgUser, request_id: &str, l: Lang) {
        let request_id = if is_request_id(request_id) { request_id.replace('-', "") } else { request_id.to_string() };
        // Подписка проверяется до любого шага входа, и только здесь, в боте
        if !self.ensure_subscribed(chat, sender.id, &request_id, None, l).await {
            return;
        }
        self.continue_login(chat, sender, &request_id, l).await;
    }

    /// Карточка устройства и срока запроса.
    fn device_quote(&self, r: &TelegramStartResult, l: Lang) -> String {
        let t = &self.theme;
        quote(&[
            t.row("devices", tr(l, "Устройство"), &format!("<b>«{}»</b>", escape(&device_label(r, l)))),
            t.row("clock", tr(l, "Запрос действует"), &format!("<b>{}</b>", tr(l, "5 минут"))),
        ])
    }

    async fn login_confirmed(&self, chat: &str, request_id: &str, l: Lang) {
        let t = &self.theme;
        let html = format!(
            "{}\n\n{}\n\n<i>{}</i>",
            t.header("success", tr(l, "Вход подтверждён"), Some(tr(l, "Можно вернуться в приложение"))),
            tr(l, "Editor Helper откроется сам, устройство привяжется автоматически."),
            tr(l, "Если вход начали не вы — нажмите «Это не я»: вход отменится, сессии закроются.")
        );
        let kb = Theme::keyboard(vec![vec![t.button("ban", tr(l, "Это не я"), &format!("login:notme:{request_id}"))]]);
        self.send_html(chat, &html, Some(kb)).await;
    }

    /// Неудачный вход: заголовок, необязательный блок и пояснение (готовый HTML).
    async fn login_failed(&self, chat: &str, title: &str, lines: Vec<String>, note: &str, markup: Option<Value>) {
        let t = &self.theme;
        let mut html = t.title("error", title);
        if !lines.is_empty() {
            html += &format!("\n\n{}", quote(&lines));
        }
        if !note.is_empty() {
            html += &format!("\n\n{note}");
        }
        self.send_html(chat, &html, markup).await;
    }

    fn devices_and_support(&self, l: Lang) -> Value {
        let t = &self.theme;
        Theme::keyboard(vec![vec![
            t.button("devices", tr(l, "Мои устройства"), "mydev"),
            t.url_button("support", tr(l, "Техническая поддержка"), eh_shared::links::SUPPORT_URL),
        ]])
    }

    async fn continue_login(&self, chat: &str, sender: &TgUser, request_id: &str, l: Lang) {
        let (rid, tg, user, first, chat_id) = (request_id.to_string(), sender.id, sender.username.clone(), sender.first_name.clone(), chat.to_string());
        let result = match self.db(move |s| s.begin_telegram_confirmation(&rid, tg, user.as_deref(), first.as_deref(), Some(&chat_id))).await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("Login confirmation failed: {e}");
                return;
            }
        };
        let t = &self.theme;
        match result.outcome {
            StartOutcome::AskConfirm => {
                let header = if result.new_device {
                    t.header("security", tr(l, "Вход на новом компьютере"), Some(tr(l, "Первый вход в этот аккаунт на этом устройстве")))
                } else {
                    t.header("key", tr(l, "Вход в Editor Helper"), Some(tr(l, "Подтвердите, что это вы")))
                };
                let html = format!(
                    "{}\n\n{}\n\n<i>{}</i>",
                    header,
                    self.device_quote(&result, l),
                    tr(l, "Нажимайте «Да, войти», только если вход начали вы сами. Если вы ничего не запускали — нажмите «Это не я».")
                );
                let kb = Theme::keyboard(vec![vec![
                    t.button("success", tr(l, "Да, войти"), &format!("login:yes:{request_id}")),
                    t.button("ban", tr(l, "Это не я"), &format!("login:deny:{request_id}")),
                ]]);
                self.send_html(chat, &html, Some(kb)).await
            }
            StartOutcome::Confirmed => self.login_confirmed(chat, request_id, l).await,
            StartOutcome::DeviceMismatch => {
                let bound = result
                    .bound_device_label
                    .as_deref()
                    .filter(|x| !x.trim().is_empty())
                    .map(|x| format!("<b>«{}»</b>", escape(x)))
                    .unwrap_or_else(|| tr(l, "другому компьютеру").into());
                self.login_failed(
                    chat,
                    tr(l, "Вход не выполнен"),
                    vec![
                        t.row("devices", tr(l, "Это устройство"), &format!("<b>«{}»</b>", escape(&device_label(&result, l)))),
                        t.row("lock", tr(l, "Аккаунт привязан к"), &bound),
                    ],
                    &self.unbind_via_support(sender.id, l),
                    Some(self.devices_and_support(l)),
                )
                .await
            }
            StartOutcome::Blocked => {
                let kb = Theme::keyboard(vec![vec![t.url_button("support", tr(l, "Техническая поддержка"), eh_shared::links::SUPPORT_URL)]]);
                self.login_failed(chat, tr(l, "Аккаунт заблокирован"), vec![], tr(l, "Вход невозможен. Если это ошибка — напишите в поддержку."), Some(kb)).await
            }
            StartOutcome::Taken => {
                self.login_failed(
                    chat,
                    tr(l, "Запрос уже используется"),
                    vec![],
                    tr(l, "Его открыл другой аккаунт Telegram. Нажмите «Продолжить через Telegram» в Editor Helper ещё раз."),
                    None,
                )
                .await
            }
            StartOutcome::NotFound => {
                self.login_failed(
                    chat,
                    tr(l, "Запрос входа не найден"),
                    vec![],
                    tr(l, "Он истёк или уже использован. Нажмите «Продолжить через Telegram» в Editor Helper ещё раз."),
                    None,
                )
                .await
            }
        }
    }

    /// Как сменить компьютер: отвязку делает владелец по обращению в поддержку (с Telegram ID).
    fn unbind_via_support(&self, telegram_id: i64, l: Lang) -> String {
        format!(
            "{}\n\n<i>{}</i>",
            trf(
                l,
                "Аккаунт работает на одном компьютере. Перешли на новый — напишите в поддержку @editorhelper_support и укажите ваш Telegram ID: <code>{0}</code>. Устройство отвяжут, после этого войдите снова.",
                &[&telegram_id.to_string()]
            ),
            tr(l, "Если вход начали не вы, ничего не делайте.")
        )
    }

    /// Любая ошибка Telegram — «не подтверждено»: без ответа подписанным считать нельзя.
    async fn check_subscription(&self, user_id: i64) -> Subscription {
        let Some(channel) = &self.config.telegram_channel else { return Subscription::NotRequired };
        match self.bot.get_chat_member_strict(channel, user_id).await {
            Ok(m) if m.has_active_membership() => Subscription::Subscribed,
            Ok(_) => Subscription::NotSubscribed,
            Err(e) => {
                tracing::warn!("Не удалось проверить подписку пользователя на канал: {}", e.0);
                Subscription::Unavailable
            }
        }
    }

    fn channel_link(&self) -> Option<String> {
        if let Some(url) = self.config.telegram_channel_url.as_deref() {
            if let Ok(u) = url::Url::parse(url) {
                if u.scheme() == "https" || u.scheme() == "http" {
                    return Some(url.to_string());
                }
            }
        }
        let channel = self.config.telegram_channel.as_deref()?;
        (channel.starts_with('@') && channel.len() > 1).then(|| format!("https://t.me/{}", &channel[1..]))
    }

    async fn ensure_subscribed(&self, chat: &str, user_id: i64, request_id: &str, callback_id: Option<&str>, l: Lang) -> bool {
        let status = self.check_subscription(user_id).await;
        match status {
            Subscription::NotRequired => return true,
            Subscription::Subscribed => {
                if let Some(id) = callback_id {
                    self.answer(id, Some(tr(l, "Подписка подтверждена."))).await;
                }
                return true;
            }
            _ => {}
        }
        let t = &self.theme;
        let not_subscribed = matches!(status, Subscription::NotSubscribed);
        let mut rows = vec![];
        if let (true, Some(link)) = (not_subscribed, self.channel_link()) {
            rows.push(vec![t.url_button("send", tr(l, "Подписаться на канал"), &link)]);
        }
        rows.push(vec![t.button("update", tr(l, "Проверить подписку"), &format!("login:sub:{request_id}"))]);
        if let Some(id) = callback_id {
            self.answer(id, Some(if not_subscribed { tr(l, "Подписка не найдена.") } else { tr(l, "Не удалось проверить подписку.") })).await;
        }
        let html = if not_subscribed {
            format!(
                "{}\n\n{}",
                t.header("security", tr(l, "Нужна подписка на канал"), Some(tr(l, "Вход — для подписчиков канала"))),
                tr(l, "Чтобы войти, подпишитесь на канал Editor Helper, затем нажмите «Проверить подписку».")
            )
        } else {
            format!("{}\n\n{}", t.title("warning", tr(l, "Не удалось проверить подписку")), tr(l, "Telegram сейчас не ответил. Нажмите «Проверить подписку» ещё раз чуть позже."))
        };
        self.send_html(chat, &html, Some(Theme::keyboard(rows))).await;
        false
    }

    async fn handle_login_callback(&self, cb: &TgCallbackQuery, parts: &[&str], l: Lang) {
        let chat = cb.message.as_ref().and_then(|m| m.chat.as_ref()).map(|c| c.id.to_string()).unwrap_or_default();
        let Some(sender) = cb.from.clone() else { return };
        if parts.len() < 3 || !is_request_id(parts[2]) {
            self.answer(&cb.id, Some(tr(l, "Кнопка недействительна."))).await;
            return;
        }
        let request_id = parts[2].to_string();
        let t = &self.theme;
        match parts[1] {
            "sub" => {
                if self.ensure_subscribed(&chat, sender.id, &request_id, Some(&cb.id), l).await {
                    self.continue_login(&chat, &sender, &request_id, l).await;
                }
            }
            "yes" => {
                // Подписку могли снять между Start и «Да»
                if !self.ensure_subscribed(&chat, sender.id, &request_id, Some(&cb.id), l).await {
                    return;
                }
                let (rid, tg) = (request_id.clone(), sender.id);
                let Ok(result) = self.db(move |s| s.confirm_telegram_login(&rid, tg)).await else { return };
                match result.outcome {
                    StartOutcome::Confirmed => {
                        self.answer(&cb.id, Some(tr(l, "Вход подтверждён."))).await;
                        self.login_confirmed(&chat, &request_id, l).await;
                    }
                    StartOutcome::DeviceMismatch => {
                        self.answer(&cb.id, Some(tr(l, "Вход отклонён."))).await;
                        self.login_failed(&chat, tr(l, "Вход не выполнен"), vec![], &self.unbind_via_support(sender.id, l), Some(self.devices_and_support(l))).await;
                    }
                    StartOutcome::Blocked => {
                        self.answer(&cb.id, Some(tr(l, "Аккаунт заблокирован."))).await;
                        let kb = Theme::keyboard(vec![vec![t.url_button("support", tr(l, "Техническая поддержка"), eh_shared::links::SUPPORT_URL)]]);
                        self.login_failed(&chat, tr(l, "Аккаунт заблокирован"), vec![], tr(l, "Вход невозможен. Если это ошибка — напишите в поддержку."), Some(kb)).await;
                    }
                    _ => self.answer(&cb.id, Some(tr(l, "Запрос устарел. Нажмите «Продолжить через Telegram» в Editor Helper ещё раз."))).await,
                }
            }
            "deny" => {
                let (rid, tg) = (request_id.clone(), sender.id);
                let declined = self.db(move |s| s.decline_telegram_challenge(&rid, tg, "user_declined")).await.unwrap_or(false);
                self.answer(&cb.id, Some(if declined { tr(l, "Вход отменён.") } else { tr(l, "Кнопка устарела.") })).await;
                if declined {
                    let html = format!("{}\n\n{}", t.title("ban", tr(l, "Вход отменён")), tr(l, "Если захотите войти — нажмите «Продолжить через Telegram» в Editor Helper."));
                    self.send_html(&chat, &html, None).await;
                }
            }
            "notme" => {
                let (rid, tg) = (request_id.clone(), sender.id);
                let (declined, revoked, unbound) = self.db(move |s| s.revoke_login(&rid, tg)).await.unwrap_or((false, 0, false));
                self.answer(&cb.id, Some(tr(l, "Готово."))).await;
                let mut lines = vec![];
                if revoked > 0 {
                    lines.push(t.row("lock", tr(l, "Закрыто сессий"), &format!("<b>{revoked}</b>")));
                }
                if unbound {
                    lines.push(t.row("devices", tr(l, "Устройство"), &format!("<b>{}</b>", tr(l, "отвязано"))));
                }
                if !(declined || revoked > 0) {
                    lines.push(t.row("info", tr(l, "Запрос"), tr(l, "уже не действовал")));
                }
                let html = format!(
                    "{}\n\n{}\n\n<i>{}</i>",
                    t.title("ban", tr(l, "Вход отменён")),
                    quote(&lines),
                    tr(l, "Если кажется, что кто-то пытается войти в ваш аккаунт, напишите в поддержку.")
                );
                self.send_html(&chat, &html, Some(self.devices_and_support(l))).await;
            }
            // в том числе кнопки с числами из старых сообщений
            _ => self.answer(&cb.id, Some(tr(l, "Эта кнопка устарела. Нажмите «Продолжить через Telegram» в Editor Helper ещё раз."))).await,
        }
    }

    async fn handle_callback(&self, cb: &TgCallbackQuery) {
        let (Some(from), Some(chat), Some(data)) =
            (cb.from.as_ref(), cb.message.as_ref().and_then(|m| m.chat.as_ref()), cb.data.as_deref().filter(|d| !d.trim().is_empty()))
        else {
            return;
        };
        let chat = chat.id.to_string();
        let parts: Vec<&str> = data.split(':').collect();
        // Выбор языка: первый запуск (lang, с продолжением /start) и настройки (setlang)
        if (parts[0] == "lang" || parts[0] == "setlang") && parts.len() >= 2 {
            let Some(chosen) = Lang::parse(parts[1]) else {
                return self.answer(&cb.id, None).await;
            };
            let saved = self.save_lang(from.id, chosen).await;
            self.answer(&cb.id, Some(if saved { tr(chosen, "Язык сохранён.") } else { tr(chosen, "Не удалось сохранить язык. Попробуйте ещё раз.") })).await;
            if parts[0] == "setlang" {
                return self.show_settings(&chat, chosen).await;
            }
            // Продолжение того, с чем пришли: запрос входа или главное меню
            let payload = parts.get(2).copied().unwrap_or_default();
            if is_start_payload(payload) && !payload.is_empty() {
                if payload == "support" || payload.starts_with("sup_") {
                    return self.show_support(&chat, chosen).await;
                }
                return self.handle_login_deep_link(&chat, from, payload, chosen).await;
            }
            return self.show_main_menu(&chat, from.id, chosen).await;
        }
        let l = self.lang(from.id).await;
        match parts[0] {
            "login" => return self.handle_login_callback(cb, &parts, l).await,
            "ownerpanic" => return self.handle_owner_panic(cb, &chat).await,
            "mydev" | "mydevask" | "mydevunbind" | "mydevcancel" => return self.handle_my_device(cb, &parts, l).await,
            "noop" => return self.answer(&cb.id, None).await,
            "menu" => {
                self.answer(&cb.id, None).await;
                return self.show_main_menu(&chat, from.id, l).await;
            }
            "settings" => {
                self.answer(&cb.id, None).await;
                return self.show_settings(&chat, l).await;
            }
            "installer" => {
                self.answer(&cb.id, None).await;
                let (service, bot, theme, chat) = (self.downloads.clone(), self.bot.clone(), self.theme.clone(), chat.clone());
                let (identity, telegram_id) = (self.identity.clone(), from.id);
                tokio::spawn(async move {
                    let delivery = service.deliver_for_user(&bot, &theme, &chat, identity.clone(), telegram_id, l);
                    tokio::pin!(delivery);
                    let mut tick = tokio::time::interval(Duration::from_secs(1));
                    loop {
                        tokio::select! { biased;
                            _=tick.tick()=> {
                                let allowed=identity.run(move|s|s.access_for_telegram(telegram_id)).await.is_ok_and(|a|a.status==crate::auth::access::UserStatus::Active);
                                if !allowed {
                                    let kb=Theme::keyboard(vec![vec![theme.url_button("support",tr(l, "Техническая поддержка"),eh_shared::links::SUPPORT_URL)]]);
                                    let _=bot.send_message(&chat,tr(l, crate::auth::access::RESTRICTED),Some(kb)).await;
                                    break;
                                }
                            }
                            _=&mut delivery=>break,
                        }
                    }
                });
                return;
            }
            "dl" => {
                self.answer(&cb.id, None).await;
                return self.show_download(&chat, l).await;
            }
            "howto" => {
                self.answer(&cb.id, None).await;
                return self.show_howto(&chat, l).await;
            }
            _ => {}
        }
        let actor = match self.authorized_user(from.id).await {
            Some(u) => Some(u),
            None => self.self_user(from.id).await,
        };
        let Some(actor) = actor else {
            self.answer(&cb.id, Some(tr(l, "Доступ запрещён."))).await;
            return;
        };
        let owner = actor.role == UserRole::Owner;
        let num = |i: usize| parts.get(i).and_then(|p| p.parse::<i64>().ok());
        match parts[0] {
            "me" => {
                self.answer(&cb.id, None).await;
                self.show_self_info(&chat, &actor, l).await;
            }
            "users" if self.has_permission(actor.id, "manage_users").await => {
                self.answer(&cb.id, None).await;
                self.show_users(&chat).await;
            }
            "find" if self.has_permission(actor.id, "manage_users").await => self.answer(&cb.id, Some("Отправьте /find <ID> или /find <Telegram ID>.")).await,
            "user" if parts.len() == 2 && num(1).is_some() && self.has_permission(actor.id, "manage_users").await => {
                self.answer(&cb.id, None).await;
                self.show_user(&chat, &actor, &num(1).unwrap().to_string()).await;
            }
            "audit" if self.has_permission(actor.id, "view_audit").await => {
                self.answer(&cb.id, None).await;
                self.show_audit(&chat).await;
            }
            "refresh" => {
                self.answer(&cb.id, Some(tr(l, "Данные обновлены."))).await;
                self.show_main_menu(&chat, from.id, l).await;
            }
            "role" if owner && parts.len() == 3 && num(1).is_some() && UserRole::parse(parts[2]).is_some() => {
                self.answer(&cb.id, None).await;
                self.ask_confirmation(&chat, &actor, from.id, "role", num(1).unwrap(), UserRole::parse(parts[2]).unwrap().as_str()).await;
            }
            "beta" if owner && parts.len() == 3 && num(1).is_some() && parse_bool(parts[2]).is_some() => {
                self.answer(&cb.id, None).await;
                self.ask_confirmation(&chat, &actor, from.id, "beta", num(1).unwrap(), bool_text(parse_bool(parts[2]).unwrap())).await;
            }
            "block" if owner && parts.len() == 3 && num(1).is_some() && parse_bool(parts[2]).is_some() => {
                self.answer(&cb.id, None).await;
                self.ask_confirmation(&chat, &actor, from.id, "block", num(1).unwrap(), bool_text(parse_bool(parts[2]).unwrap())).await;
            }
            "revoke" if owner && parts.len() == 2 && num(1).is_some() => {
                self.answer(&cb.id, None).await;
                self.ask_confirmation(&chat, &actor, from.id, "revoke", num(1).unwrap(), "").await;
            }
            "mnt" if owner && parts.len() == 3 => {
                self.answer(&cb.id, None).await;
                self.maintenance_callback(&chat, &actor, parts[1], parts[2]).await;
            }
            "bc" if owner && parts.len() >= 2 => self.broadcast_callback(cb, &chat, &actor, &parts).await,
            "device" if owner && parts.len() == 2 && num(1).is_some() => {
                self.answer(&cb.id, None).await;
                self.ask_confirmation(&chat, &actor, from.id, "unbind", num(1).unwrap(), "").await;
            }
            "confirm" if parts.len() == 2 => match self.pending.try_consume(parts[1], from.id) {
                Some(pending) => {
                    self.answer(&cb.id, None).await;
                    let fresh = match self.authorized_user(from.id).await {
                        Some(u) => Some(u),
                        None => self.self_user(from.id).await,
                    };
                    match fresh.filter(|f| f.id == pending.actor_user_id) {
                        None => self.send(&chat, "Права изменились, операция отменена.", None).await,
                        Some(f) => self.execute_pending(&chat, &f, &pending).await,
                    }
                }
                None => self.answer(&cb.id, Some(tr(l, "Кнопка устарела или не принадлежит вам."))).await,
            },
            "cancel" if parts.len() == 2 && self.pending.try_cancel(parts[1], from.id) => {
                self.answer(&cb.id, Some("Отменено.")).await;
                self.send(&chat, "Операция отменена.", None).await;
            }
            _ => self.answer(&cb.id, Some(tr(l, "Кнопка устарела или не принадлежит вам."))).await,
        }
    }

    async fn handle_owner_panic(&self, cb: &TgCallbackQuery, chat: &str) {
        let Some(from) = &cb.from else { return };
        // Только настоящий владелец из конфигурации, а не любой, у кого есть это сообщение
        if self.config.owner_telegram_id != Some(from.id) {
            self.answer(&cb.id, Some("Доступ запрещён.")).await;
            return;
        }
        let Some(owner) = self.find_user(from.id.to_string()).await.filter(|u| u.role == UserRole::Owner) else {
            self.answer(&cb.id, Some("Аккаунт владельца не найден.")).await;
            return;
        };
        let oid = owner.id;
        let (ok, msg) = self.db(move |s| s.revoke_all_sessions(oid, oid)).await.unwrap_or((false, "Ошибка сервера.".into()));
        self.answer(&cb.id, Some(if ok { "Сессии закрыты." } else { "Не удалось закрыть сессии." })).await;
        let tail = if ok {
            "\nЕсли подозреваете чужой вход, проверьте привязку устройства в админ-панели и смените токен бота в BotFather."
        } else {
            ""
        };
        self.send(chat, &format!("{}{msg}{tail}", if ok { "✅ " } else { "⛔ " }), None).await;
    }

    async fn show_main_menu(&self, chat: &str, telegram_id: i64, l: Lang) {
        let user = match self.authorized_user(telegram_id).await {
            Some(u) => Some(u),
            None => self.self_user(telegram_id).await,
        };
        let t = &self.theme;
        let Some(user) = user else {
            // Ещё не входил: что умеет бот, как войти, загрузка и поддержка (в том числе с проблемой входа)
            let html = format!(
                "{}\n\n{}\n\n<i>{}</i>",
                t.header("logo", "Editor Helper", Some(tr(l, "Плагины, скрипты и программы для монтажа — в одном приложении"))),
                quote(&[
                    t.item("download", tr(l, "Скачайте"), tr(l, "установщик для Windows")),
                    t.item("key", tr(l, "Войдите"), tr(l, "в приложении нажмите «Продолжить через Telegram», подтверждение придёт сюда")),
                    t.item("support", tr(l, "Поддержка"), tr(l, "официальный аккаунт @editorhelper_support")),
                ]),
                tr(l, "Пароль Telegram не нужен: вход подтверждается кнопкой в этом чате.")
            );
            let rows = vec![
                vec![t.button("download", tr(l, "Скачать Editor Helper"), "dl")],
                vec![t.button("key", tr(l, "Как войти"), "howto"), t.button("settings", tr(l, "Настройки"), "settings")],
                vec![t.url_button("support", tr(l, "Техническая поддержка"), eh_shared::links::SUPPORT_URL)],
            ];
            self.screen(chat, &html, Some(Theme::keyboard(rows))).await;
            return;
        };
        let kb = self.main_keyboard(&user, l).await;
        let name = user.display_name.trim();
        let uid = user.id;
        let device = self.db(move |s| s.get_device(uid)).await.ok().flatten();
        let device = match device {
            Some(d) => format!("<b>{}</b>", escape(d.device_label.as_deref().filter(|x| !x.trim().is_empty()).unwrap_or(tr(l, "привязано")))),
            None => tr(l, "не привязано").into(),
        };
        let html = format!(
            "{}\n\n{}\n\n<i>{}</i>",
            t.header("logo", "Editor Helper", Some(tr(l, "Главное меню"))),
            quote(&[
                t.row("user", tr(l, "Аккаунт"), &format!("<b>{}</b>", escape(if name.is_empty() { tr(l, "без имени") } else { name }))),
                t.row("security", tr(l, "Роль"), &format!("<b>{}</b>", role_name(&user, l))),
                t.row("devices", tr(l, "Устройство"), &device),
            ]),
            tr(l, "Выберите раздел.")
        );
        self.screen(chat, &html, Some(kb)).await;
    }

    async fn show_support(&self, chat: &str, l: Lang) {
        let html = format!(
            "{}\n\n{}",
            self.theme.header("support", tr(l, "Техническая поддержка"), Some(tr(l, "Напишите напрямую @editorhelper_support"))),
            tr(l, "Чтобы перенести аккаунт на другой компьютер, укажите в сообщении свой Telegram ID — устройство отвяжут вручную.")
        );
        let kb = Theme::keyboard(vec![
            vec![self.theme.url_button("support", tr(l, "Техническая поддержка"), eh_shared::links::SUPPORT_URL)],
            vec![self.theme.button("back", tr(l, "Меню"), "menu")],
        ]);
        self.screen(chat, &html, Some(kb)).await;
    }

    async fn show_download(&self, chat: &str, l: Lang) {
        let t = &self.theme;
        let html = format!(
            "{}\n\n{}",
            t.header("download", tr(l, "Скачать Editor Helper"), Some(tr(l, "Для Windows"))),
            quote(&[
                t.item("install", tr(l, "Установщик"), tr(l, "кнопка «Скачать установщик» проверяет последний Stable, SHA-256 и подпись")),
                t.item("key", tr(l, "Вход"), tr(l, "после установки нажмите «Продолжить через Telegram» — подтверждение придёт в этот чат")),
                t.item("security", tr(l, "Безопасность"), tr(l, "без подтверждённого Stable бот не отправляет файл; на странице релизов остаются исторические версии")),
            ])
        );
        let mut rows = vec![];
        rows.push(vec![t.button("download", tr(l, "Скачать установщик"), "installer")]);
        if let Some(url) = self.download_url() {
            rows.push(vec![t.url_button("download", tr(l, "Открыть страницу загрузки"), &url)]);
        }
        if let Some(channel) = self.channel_link() {
            rows.push(vec![t.url_button("send", tr(l, "Канал Editor Helper"), &channel)]);
        }
        rows.push(vec![t.button("key", tr(l, "Как войти"), "howto"), t.button("back", tr(l, "Меню"), "menu")]);
        self.screen(chat, &html, Some(Theme::keyboard(rows))).await;
    }

    async fn show_howto(&self, chat: &str, l: Lang) {
        let t = &self.theme;
        let html = format!(
            "{}\n\n{}\n\n<i>{}</i>",
            t.header("key", tr(l, "Как войти"), Some(tr(l, "Пароль Telegram не нужен"))),
            quote(&[
                format!("<b>1.</b> {}", tr(l, "Откройте Editor Helper и нажмите «Продолжить через Telegram».")),
                format!("<b>2.</b> {}", tr(l, "Telegram откроет этот чат — нажмите «Запустить».")),
                format!("<b>3.</b> {}", tr(l, "Если бот попросит — подпишитесь на канал.")),
                format!("<b>4.</b> {}", tr(l, "Нажмите «Да, войти» — приложение продолжит само.")),
            ]),
            tr(l, "Запрос входа действует 5 минут. Аккаунт работает на одном компьютере.")
        );
        let kb = Theme::keyboard(vec![
            vec![t.button("download", tr(l, "Скачать"), "dl"), t.url_button("support", tr(l, "Техническая поддержка"), eh_shared::links::SUPPORT_URL)],
            vec![t.button("back", tr(l, "Меню"), "menu")],
        ]);
        self.screen(chat, &html, Some(kb)).await;
    }

    async fn main_keyboard(&self, user: &AuthUser, l: Lang) -> Value {
        let t = &self.theme;
        let mut rows = vec![
            vec![t.button("user", tr(l, "Мой аккаунт"), "me"), t.button("devices", tr(l, "Устройства"), "mydev")],
            vec![t.url_button("support", tr(l, "Техническая поддержка"), eh_shared::links::SUPPORT_URL)],
            vec![t.button("download", tr(l, "Скачать Editor Helper"), "dl"), t.button("settings", tr(l, "Настройки"), "settings")],
        ];
        if self.has_permission(user.id, "manage_users").await {
            rows.push(vec![t.button("users", tr(l, "Пользователи"), "users"), t.button("search", tr(l, "Найти"), "find")]);
        }
        if self.has_permission(user.id, "view_audit").await {
            rows.push(vec![t.button("list", tr(l, "Журнал действий"), "audit")]);
        }
        rows.push(vec![t.button("update", tr(l, "Обновить"), "refresh")]);
        Theme::keyboard(rows)
    }

    async fn self_user(&self, telegram_id: i64) -> Option<AuthUser> {
        self.find_user(telegram_id.to_string()).await.filter(|u| !u.is_blocked)
    }

    /// Админ-меню только у владельца по постоянному Telegram ID из конфигурации.
    async fn authorized_user(&self, telegram_id: i64) -> Option<AuthUser> {
        if self.config.owner_telegram_id != Some(telegram_id) {
            return None;
        }
        let _ = self.db(move |s| s.ensure_configured_owner(telegram_id)).await;
        self.find_user(telegram_id.to_string()).await.filter(|u| !u.is_blocked && u.role == UserRole::Owner)
    }

    async fn restricted_user(&self, telegram_id: i64, chat: &str) -> bool {
        let access = self.db(move |s| s.access_for_telegram(telegram_id)).await;
        if access.is_ok_and(|a| a.status == crate::auth::access::UserStatus::Active) {
            return false;
        }
        let l = self.lang(telegram_id).await;
        let kb = Theme::keyboard(vec![vec![self.theme.url_button("support", tr(l, "Техническая поддержка"), eh_shared::links::SUPPORT_URL)]]);
        self.send(chat, tr(l, crate::auth::access::RESTRICTED), Some(kb)).await;
        true
    }

    /// «Мои устройства». Отвязать устройство сам пользователь не может: только владелец
    /// по обращению в поддержку. Кнопки отвязки из старых сообщений (mydevask, mydevunbind)
    /// ничего не меняют — показывают, как отвязать через поддержку.
    async fn handle_my_device(&self, cb: &TgCallbackQuery, parts: &[&str], l: Lang) {
        let chat = cb.message.as_ref().and_then(|m| m.chat.as_ref()).map(|c| c.id.to_string()).unwrap_or_default();
        let Some(telegram_id) = cb.from.as_ref().map(|f| f.id) else { return };
        match parts[0] {
            "mydev" => self.answer(&cb.id, None).await,
            _ => {
                tracing::info!("Self-service device unbinding refused (old button): {}", parts[0]);
                self.answer(&cb.id, Some(tr(l, "Отвязка устройства — через поддержку."))).await;
            }
        }
        self.show_my_devices(&chat, telegram_id, l).await;
    }

    async fn show_my_devices(&self, chat: &str, telegram_id: i64, l: Lang) {
        let t = &self.theme;
        let Some(me) = self.self_user(telegram_id).await else {
            let html = format!("{}\n\n{}", t.title("devices", tr(l, "Аккаунт не найден")), tr(l, "Сначала войдите через Editor Helper — компьютер привяжется сам."));
            let kb = Theme::keyboard(vec![vec![t.button("key", tr(l, "Как войти"), "howto"), t.button("back", tr(l, "Меню"), "menu")]]);
            self.screen(chat, &html, Some(kb)).await;
            return;
        };
        let uid = me.id;
        let back = t.button("back", tr(l, "Меню"), "menu");
        let id_row = t.row("key", "Telegram ID", &format!("<code>{telegram_id}</code>"));
        match self.db(move |s| s.get_device(uid)).await.ok().flatten() {
            None => {
                let html = format!(
                    "{}\n\n{}\n\n{}",
                    t.header("devices", tr(l, "Мои устройства"), None),
                    quote(&[t.row("devices", tr(l, "Устройство"), tr(l, "не привязано")), id_row]),
                    tr(l, "Войдите через Editor Helper — компьютер привяжется автоматически при первом входе.")
                );
                self.screen(chat, &html, Some(Theme::keyboard(vec![vec![back]]))).await
            }
            Some(b) => {
                let label = b.device_label.filter(|x| !x.trim().is_empty()).unwrap_or_else(|| tr(l, "Устройство").into());
                let owner = me.role == UserRole::Owner;
                let html = format!(
                    "{}\n\n{}\n\n<i>{}</i>",
                    t.header("devices", tr(l, "Мои устройства"), Some(tr(l, "К аккаунту привязан один компьютер"))),
                    quote(&[
                        format!("{} <b>{}</b>", t.icon("devices"), escape(&label)),
                        t.row("clock", tr(l, "Привязано"), &format!("{} UTC", b.bound_at.format("%d.%m.%Y %H:%M"))),
                        t.row("update", tr(l, "Последний вход"), &format!("{} UTC", b.last_seen_at.format("%d.%m.%Y %H:%M"))),
                        id_row,
                    ]),
                    if owner {
                        tr(l, "Сменили компьютер? Отвяжите устройство кнопкой ниже и войдите с нового компьютера.")
                    } else {
                        tr(l, "Сменили компьютер? Напишите в поддержку и укажите ваш Telegram ID — устройство отвяжут вручную, после этого войдите с нового компьютера.")
                    }
                );
                // владельцу писать в поддержку некому — отвязка с подтверждением, как в карточке пользователя
                let first = if owner {
                    t.button("devices", tr(l, "Отвязать устройство"), &format!("device:{uid}"))
                } else {
                    t.url_button("support", tr(l, "Написать в поддержку"), eh_shared::links::SUPPORT_URL)
                };
                let kb = Theme::keyboard(vec![vec![first], vec![back]]);
                self.screen(chat, &html, Some(kb)).await;
            }
        }
    }

    async fn show_users(&self, chat: &str) {
        let t = &self.theme;
        let users = self.db(|s| s.list_users(None)).await.unwrap_or_default();
        let mut rows: Vec<Vec<Value>> = users
            .iter()
            .take(20)
            .map(|u| {
                let label = format!("{} · {}{}", u.display_name, role_name(u, Lang::Ru), if u.is_blocked { " · заблокирован" } else { "" });
                vec![t.button(if u.is_blocked { "ban" } else { "user" }, &label, &format!("user:{}", u.id))]
            })
            .collect();
        rows.push(vec![t.button("back", "Меню", "menu")]);
        let html = format!(
            "{}\n\n<i>Поиск: /find &lt;ID&gt; или /find &lt;Telegram ID&gt;.</i>",
            t.header("users", "Пользователи", Some(&format!("Показано {} из {}", users.len().min(20), users.len())))
        );
        self.screen(chat, &html, Some(Theme::keyboard(rows))).await;
    }

    async fn show_user(&self, chat: &str, actor: &AuthUser, key: &str) {
        let t = &self.theme;
        let Some(target) = self.find_user(key.to_string()).await else {
            self.send_html(chat, &format!("{} Пользователь не найден.", t.icon("error")), None).await;
            return;
        };
        let tid = target.id;
        let roles = self.db(move |s| s.get_user_roles(tid)).await.unwrap_or_default();
        let mut rows = vec![];
        // Привилегии меняет только Owner: право manage_users этого не даёт
        if actor.role == UserRole::Owner && actor.id != target.id && target.role != UserRole::Owner {
            rows.push(vec![t.button(
                "sparkles",
                if target.is_beta_tester { "Отозвать бета-канал" } else { "Выдать бета-канал" },
                &format!("beta:{}:{}", target.id, bool_text(!target.is_beta_tester)),
            )]);
            rows.push(vec![
                t.button(
                    "ban",
                    if target.is_blocked { "Разблокировать" } else { "Блокировать" },
                    &format!("block:{}:{}", target.id, bool_text(!target.is_blocked)),
                ),
                t.button("lock", "Отозвать сессии", &format!("revoke:{}", target.id)),
            ]);
        }
        // своё устройство владелец тоже отвязывает сам: поддержка — это он же
        if actor.role == UserRole::Owner && (actor.id == target.id || target.role != UserRole::Owner) && self.db(move |s| s.get_device(tid)).await.ok().flatten().is_some() {
            rows.push(vec![t.button("devices", "Отвязать устройство", &format!("device:{}", target.id))]);
        }
        rows.push(vec![t.button("back", "Назад", if actor.role == UserRole::Owner { "users" } else { "menu" })]);
        let mut lines = vec![
            t.row("info", "ID", &format!("<code>{}</code>", target.id)),
            t.row("key", "Telegram ID", &target.telegram_id.map(|v| format!("<code>{v}</code>")).unwrap_or_else(|| "не привязан".into())),
            t.row("security", "Роль", &format!("<b>{}</b>", role_name(&target, Lang::Ru))),
        ];
        if !roles.is_empty() {
            lines.push(t.row("list", "Доп. роли", &escape(&roles.iter().map(|r| r.name.clone()).collect::<Vec<_>>().join(", "))));
        }
        lines.push(t.row("sparkles", "Бета-канал", if target.is_beta_tester { "<b>открыт</b>" } else { "закрыт" }));
        lines.push(t.row(if target.is_blocked { "ban" } else { "success" }, "Статус", if target.is_blocked { "<b>заблокирован</b>" } else { "активен" }));
        lines.push(t.row("clock", "Регистрация", &format!("{} UTC", target.created_at.format("%d.%m.%Y %H:%M"))));
        let html = format!("{}\n\n{}", t.title("user", &target.display_name), quote(&lines));
        self.screen(chat, &html, Some(Theme::keyboard(rows))).await;
    }

    async fn show_self_info(&self, chat: &str, actor: &AuthUser, l: Lang) {
        let t = &self.theme;
        let aid = actor.id;
        let roles = self.db(move |s| s.get_user_roles(aid)).await.unwrap_or_default();
        let mut lines = vec![
            t.row("user", tr(l, "Имя"), &format!("<b>{}</b>", escape(&actor.display_name))),
            t.row("key", "Telegram ID", &format!("<code>{}</code>", actor.telegram_id.map(|v| v.to_string()).unwrap_or_default())),
            t.row("security", tr(l, "Роль"), &format!("<b>{}</b>", role_name(actor, l))),
        ];
        if !roles.is_empty() {
            lines.push(t.row("list", tr(l, "Доп. роли"), &escape(&roles.iter().map(|r| r.name.clone()).collect::<Vec<_>>().join(", "))));
        }
        lines.push(t.row("sparkles", tr(l, "Бета-канал"), &if actor.is_beta_tester { format!("<b>{}</b>", tr(l, "открыт")) } else { tr(l, "закрыт").to_string() }));
        lines.push(t.row("clock", tr(l, "С нами с"), &actor.created_at.format("%d.%m.%Y").to_string()));
        let html = format!("{}\n\n{}", t.header("user", tr(l, "Мой аккаунт"), Some(tr(l, "Статус: активен"))), quote(&lines));
        let kb = Theme::keyboard(vec![vec![t.button("devices", tr(l, "Устройства"), "mydev"), t.button("back", tr(l, "Меню"), "menu")]]);
        self.screen(chat, &html, Some(kb)).await;
    }

    // ------------------------------------------------------------ язык

    /// Выбранный язык (кэш в памяти, иначе база). None — человек ещё не выбирал.
    async fn lang_of(&self, telegram_id: i64) -> Option<Lang> {
        if let Some(l) = self.langs.lock().unwrap_or_else(|e| e.into_inner()).get(&telegram_id) {
            return Some(*l);
        }
        let stored = self.db(move |s| s.get_bot_language(telegram_id)).await.ok().flatten().and_then(|c| Lang::parse(&c));
        if let Some(l) = stored {
            self.langs.lock().unwrap_or_else(|e| e.into_inner()).insert(telegram_id, l);
        }
        stored
    }

    /// Язык для ответа: выбранный, иначе русский.
    async fn lang(&self, telegram_id: i64) -> Lang {
        self.lang_of(telegram_id).await.unwrap_or_default()
    }

    async fn save_lang(&self, telegram_id: i64, l: Lang) -> bool {
        let saved = self.db(move |s| s.set_bot_language(telegram_id, l.code())).await;
        match saved {
            Ok(()) => {
                self.langs.lock().unwrap_or_else(|e| e.into_inner()).insert(telegram_id, l);
                tracing::info!("Bot language set to {}", l.code());
                true
            }
            Err(e) => {
                tracing::warn!("Bot language not saved: {e}");
                false
            }
        }
    }

    /// Первый запуск: выбор языка на двух языках сразу. `payload` — что было в /start
    /// (запрос входа): после выбора вход продолжится.
    async fn show_language_picker(&self, chat: &str, payload: &str) {
        let t = &self.theme;
        let html = format!("{}\n\nВыберите язык бота.\nChoose the bot language.", t.title("settings", "Выберите язык / Choose your language"));
        let data = |code: &str| if payload.is_empty() { format!("lang:{code}") } else { format!("lang:{code}:{payload}") };
        let kb = Theme::keyboard(vec![vec![button("Русский", &data("ru")), button("English", &data("en"))]]);
        self.send_html(chat, &html, Some(kb)).await;
    }

    /// Настройки бота: язык (переключается сразу, экран перерисовывается на новом языке).
    async fn show_settings(&self, chat: &str, l: Lang) {
        let t = &self.theme;
        let current = match l {
            Lang::Ru => "Русский",
            Lang::En => "English",
        };
        let html = format!(
            "{}\n\n{}\n\n<i>{}</i>",
            t.header("settings", tr(l, "Настройки"), None),
            quote(&[t.row("message", tr(l, "Язык"), &format!("<b>{current}</b>"))]),
            tr(l, "Выберите язык — меню и сообщения бота сразу переключатся.")
        );
        let mark = |on: bool, name: &str| if on { format!("✓ {name}") } else { name.to_string() };
        let kb = Theme::keyboard(vec![
            vec![button(&mark(l == Lang::Ru, "Русский"), "setlang:ru"), button(&mark(l == Lang::En, "English"), "setlang:en")],
            vec![t.button("back", tr(l, "Меню"), "menu")],
        ]);
        self.screen(chat, &html, Some(kb)).await;
    }

    async fn show_audit(&self, chat: &str) {
        let t = &self.theme;
        let events = self.db(|s| s.list_audit()).await.unwrap_or_default();
        let body = if events.is_empty() {
            "<i>Журнал пуст.</i>".to_string()
        } else {
            quote(
                &events
                    .iter()
                    .take(10)
                    .map(|e| {
                        format!(
                            "<code>{}</code> · {} · {}",
                            e.created_at.format("%d.%m %H:%M"),
                            escape(&e.action),
                            escape(&e.target.clone().unwrap_or_default())
                        )
                    })
                    .collect::<Vec<_>>(),
            )
        };
        let html = format!("{}\n\n{body}", t.header("list", "Журнал действий", Some("Последние 10 событий")));
        self.screen(chat, &html, Some(Theme::keyboard(vec![vec![t.button("back", "Меню", "menu")]]))).await;
    }

    async fn ask_confirmation(&self, chat: &str, actor: &AuthUser, telegram_id: i64, action: &str, target_id: i64, value: &str) {
        let ticket = uuid::Uuid::new_v4().simple().to_string();
        self.pending.add(
            ticket.clone(),
            PendingAction {
                actor_user_id: actor.id,
                actor_telegram_id: telegram_id,
                target_id,
                action: action.into(),
                value: value.into(),
                expires_at: Utc::now() + chrono::Duration::minutes(2),
            },
        );
        let t = &self.theme;
        let html = format!("{}\n\n<i>Подтверждение действует 2 минуты.</i>", t.title("warning", "Подтвердите действие"));
        let kb = Theme::keyboard(vec![vec![
            t.button("success", "Подтвердить", &format!("confirm:{ticket}")),
            t.button("close", "Отмена", &format!("cancel:{ticket}")),
        ]]);
        self.send_html(chat, &html, Some(kb)).await;
    }

    async fn execute_pending(&self, chat: &str, actor: &AuthUser, action: &PendingAction) {
        let (aid, tid, owner) = (actor.id, action.target_id, actor.role == UserRole::Owner);
        let value = action.value.clone();
        let result = match action.action.as_str() {
            "role" if owner && UserRole::parse(&value).is_some() => {
                let role = UserRole::parse(&value).unwrap();
                self.db(move |s| s.change_role(aid, tid, role)).await
            }
            "beta" if owner && parse_bool(&value).is_some() => {
                let v = parse_bool(&value).unwrap();
                self.db(move |s| s.change_beta_access(aid, tid, v)).await
            }
            "block" if owner && parse_bool(&value).is_some() => {
                let v = parse_bool(&value).unwrap();
                self.db(move |s| s.set_blocked(aid, tid, v)).await
            }
            "revoke" if owner => self.db(move |s| s.revoke_all_sessions(aid, tid)).await,
            "unbind" if owner => self.db(move |s| s.unbind_device_by_owner(aid, tid)).await,
            _ => Ok((false, "Операция не разрешена.".into())),
        };
        let (ok, msg) = result.unwrap_or((false, "Ошибка сервера.".into()));
        self.send(chat, &format!("{}{msg}", if ok { "✅ " } else { "⛔ " }), None).await;
        if ok {
            self.show_user(chat, actor, &tid.to_string()).await;
        }
    }

    // ------------------------------------------------------------ документы канала

    /// Что сделать при новом посте в канале с файлами (автоимпорт — проверить канал сразу).
    pub fn on_files_post(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *self.files_post.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    async fn handle_channel_post(&self, update: &TgUpdate) {
        let Some(post) = &update.channel_post else { return };
        // Канал с файлами программ: событие вместо ожидания следующего обхода
        if let (Some(files), Some(chat)) = (self.config.files_channel.as_deref().and_then(crate::telegram::posts::channel_key), post.chat.as_ref()) {
            let by_id = crate::telegram::posts::channel_key(&chat.id.to_string());
            let by_name = chat.username.as_deref().map(|u| format!("@{u}"));
            if by_id.as_deref() == Some(files.as_str()) || by_name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(&files)) {
                if let Some(hook) = self.files_post.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                    hook();
                }
            }
        }
        let Some(configured) = self.config.telegram_channel.as_deref().map(str::trim) else { return };
        let Some(doc) = &post.document else { return };
        let chat = post.chat.clone().unwrap_or_default();
        let chat_id = chat.id.to_string();
        if configured != chat_id && chat.username.as_deref().is_none_or(|u| u.is_empty() || !u.eq_ignore_ascii_case(configured.trim_start_matches('@'))) {
            return;
        }
        let file_name = doc.file_name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| format!("document-{}", doc.file_unique_id));
        let link = message_link(chat.username.as_deref(), &chat_id, post.message_id);
        let (doc, update_id, message_id) = (doc.clone(), update.update_id, post.message_id);
        let name = file_name.clone();
        let _ = self
            .catalog
            .update_discovered(move |data| {
                data.last_update_id = data.last_update_id.max(update_id);
                if let Some(existing) = data.documents.iter_mut().find(|d| d.file_unique_id == doc.file_unique_id) {
                    existing.message_id = message_id;
                    existing.chat_id = chat_id.clone();
                    existing.message_link = link.clone();
                    existing.seen_at = NetDate::now();
                    return;
                }
                data.documents.insert(
                    0,
                    DiscoveredDocument {
                        file_id: doc.file_id.clone(),
                        file_unique_id: doc.file_unique_id.clone(),
                        file_name: name,
                        size_bytes: doc.file_size.unwrap_or(0),
                        message_id,
                        chat_id,
                        message_link: link,
                        seen_at: NetDate::now(),
                        bound_resource_id: None,
                    },
                );
            })
            .await;
        tracing::info!("Discovered channel document: {file_name}");
    }

    async fn load_offset(&self) -> i64 {
        if self.config.telegram_channel.is_none() {
            return 0;
        }
        match self.catalog.load_discovered().await {
            Ok(d) if d.last_update_id > 0 => d.last_update_id + 1,
            _ => 0,
        }
    }

    async fn save_offset(&self, offset: i64) {
        let _ = self.catalog.update_discovered(|d| d.last_update_id = d.last_update_id.max(offset - 1)).await;
    }
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// bool.ToString() в .NET даёт «True»/«False»: кнопки старых сообщений остаются рабочими.
fn bool_text(v: bool) -> &'static str {
    if v {
        "True"
    } else {
        "False"
    }
}

fn message_link(username: Option<&str>, chat_id: &str, message_id: i64) -> Option<String> {
    if let Some(u) = username.filter(|u| !u.is_empty()) {
        return Some(format!("https://t.me/{u}/{message_id}"));
    }
    chat_id.parse::<i64>().ok().filter(|n| *n < 0).map(|n| format!("https://t.me/c/{}/{message_id}", -n - 1_000_000_000_000))
}

// ---------------------------------------------------------------- технические работы и рассылка

impl BotService {
    /// /maintenance — состояние; /maintenance on [текст]; /maintenance off. Только Owner.
    async fn handle_maintenance_command(&self, chat: &str, actor: &AuthUser, args: &str) {
        let t = &self.theme;
        let Some(m) = self.maintenance.get().cloned() else {
            self.send(chat, "Режим технических работ не настроен на этом сервере.", None).await;
            return;
        };
        let (verb, rest) = args.split_once(char::is_whitespace).map(|(a, b)| (a, b.trim())).unwrap_or((args, ""));
        let switch = match verb.to_lowercase().as_str() {
            "on" | "вкл" => Some(true),
            "off" | "выкл" => Some(false),
            "" => None,
            _ => {
                self.send(chat, "Формат: /maintenance on [текст] · /maintenance off · /maintenance", None).await;
                return;
            }
        };
        let Some(active) = switch else {
            let s = m.get();
            let html = format!(
                "{}\n\n{}\n\n<i>/maintenance on [текст] — включить, /maintenance off — выключить.</i>",
                t.title("settings", "Технические работы"),
                if s.active { format!("Включены с {} UTC.\n\n{}", s.since.as_deref().map(short_time).unwrap_or_default(), escape(s.text())) } else { "Выключены: бот работает как обычно.".into() }
            );
            self.send_html(chat, &html, None).await;
            return;
        };
        let message = (!rest.is_empty()).then(|| rest.to_string());
        let state = match m.set(active, message) {
            Ok(s) => s,
            Err(e) => {
                tracing::error!("Maintenance state not saved: {e}");
                self.send(chat, "⛔ Не удалось сохранить режим работ — ничего не изменилось.", None).await;
                return;
            }
        };
        let (aid, action) = (actor.id, if active { "maintenance.on" } else { "maintenance.off" });
        let _ = self.db(move |s| s.add_audit(Some(aid), action, None, Some("bot"))).await;
        let recipients = self.db({
            let own = actor.telegram_id;
            move |s| s.broadcast_recipients(own)
        })
        .await
        .map(|r| r.len())
        .unwrap_or(0);
        let (title, body) = if active {
            ("🔧 Технические работы включены", format!("Пользовательские функции бота остановлены, на сообщения бот отвечает:\n\n{}", self.maintenance_html(&state, Lang::Ru)))
        } else {
            ("✅ Технические работы выключены", "Бот снова работает как обычно.".to_string())
        };
        let kb = Theme::keyboard(vec![vec![
            t.button("send", &format!("Уведомить всех ({recipients})"), &format!("mnt:notify:{}", if active { "on" } else { "off" })),
            t.button("close", "Не уведомлять", "mnt:skip:0"),
        ]]);
        self.send_html(chat, &format!("<b>{title}</b>\n\n{body}"), Some(kb)).await;
    }

    async fn maintenance_callback(&self, chat: &str, actor: &AuthUser, action: &str, value: &str) {
        let Some(m) = self.maintenance.get() else { return };
        if action != "notify" {
            self.send(chat, "Хорошо, пользователи не уведомлены.", None).await;
            return;
        }
        let state = m.get();
        // кнопка из старого сообщения: режим уже другой — не рассылать противоположное
        if (value == "on") != state.active {
            self.send(chat, "Режим работ уже изменился — уведомление не отправлено.", None).await;
            return;
        }
        let html = if state.active {
            self.maintenance_html(&state, Lang::Ru)
        } else {
            "✅ <b>Editor Helper снова работает</b>\n\nТехнические работы завершены. Спасибо за терпение!".to_string()
        };
        self.launch_broadcast(chat, actor, BroadcastPayload::Html(html), "maintenance").await;
    }

    /// /broadcast: дальше бот ждёт сообщение владельца, показывает его как будет у людей и
    /// отправляет только после подтверждения.
    async fn start_broadcast(&self, chat: &str, telegram_id: i64) {
        let until = std::time::Instant::now() + Duration::from_secs(DRAFT_MINUTES * 60);
        self.drafts.lock().unwrap_or_else(|e| e.into_inner()).insert(telegram_id, Draft::Awaiting { until });
        let html = format!(
            "{}\n\n{}\n\n<i>{}</i>",
            self.theme.title("send", "Рассылка"),
            "Отправьте сообщение для всех пользователей бота: текст с форматированием или картинку с подписью. Перед отправкой я покажу, как оно будет выглядеть, и спрошу подтверждение.",
            "/cancel — отменить. Черновик действует 15 минут."
        );
        self.send_html(chat, &html, None).await;
    }

    /// Сообщение владельца, когда бот ждёт текст рассылки. true — сообщение забрано.
    async fn capture_broadcast(&self, m: &TgMessage, telegram_id: i64, chat_id: i64, text: &str) -> bool {
        let waiting = {
            let mut drafts = self.drafts.lock().unwrap_or_else(|e| e.into_inner());
            match drafts.get(&telegram_id) {
                Some(Draft::Awaiting { until }) if *until > std::time::Instant::now() => true,
                Some(Draft::Awaiting { .. }) => {
                    drafts.remove(&telegram_id);
                    false
                }
                _ => false,
            }
        };
        if !waiting {
            return false;
        }
        // повторная проверка роли: черновик мог пережить снятие прав
        if !self.is_owner(telegram_id).await {
            self.drafts.lock().unwrap_or_else(|e| e.into_inner()).remove(&telegram_id);
            return false;
        }
        let chat = chat_id.to_string();
        if text.starts_with('/') {
            if text.eq_ignore_ascii_case("/cancel") || text.eq_ignore_ascii_case("/broadcast") {
                self.drafts.lock().unwrap_or_else(|e| e.into_inner()).remove(&telegram_id);
                self.send(&chat, "Рассылка отменена.", None).await;
                return true;
            }
            self.send(&chat, "Жду сообщение для рассылки (не команду). /cancel — отменить.", None).await;
            return true;
        }
        let token = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
        let until = std::time::Instant::now() + Duration::from_secs(DRAFT_MINUTES * 60);
        self.drafts.lock().unwrap_or_else(|e| e.into_inner()).insert(telegram_id, Draft::Ready { chat: chat_id, message_id: m.message_id, token: token.clone(), until });
        let recipients = self.db(move |s| s.broadcast_recipients(Some(telegram_id))).await.map(|r| r.len()).unwrap_or(0);
        // предпросмотр — та же копия, что получат люди
        let preview = self.bot.call_json("copyMessage", json!({ "chat_id": chat_id, "from_chat_id": chat_id, "message_id": m.message_id })).await;
        if let Err(e) = preview {
            self.drafts.lock().unwrap_or_else(|e| e.into_inner()).remove(&telegram_id);
            self.send(&chat, &format!("⛔ Это сообщение нельзя разослать: {}", e.0), None).await;
            return true;
        }
        let t = &self.theme;
        let kb = Theme::keyboard(vec![vec![t.button("send", &format!("Отправить всем ({recipients})"), &format!("bc:send:{token}")), t.button("close", "Отмена", "bc:cancel")]]);
        let html = format!("{}\n\nВыше — так сообщение увидят пользователи. Получателей: <b>{recipients}</b>.", t.title("send", "Предпросмотр рассылки"));
        self.send_html(&chat, &html, Some(kb)).await;
        true
    }

    async fn broadcast_callback(&self, cb: &TgCallbackQuery, chat: &str, actor: &AuthUser, parts: &[&str]) {
        let Some(tg) = cb.from.as_ref().map(|f| f.id) else { return };
        let draft = self.drafts.lock().unwrap_or_else(|e| e.into_inner()).remove(&tg);
        match (parts[1], draft) {
            ("send", Some(Draft::Ready { chat: from_chat, message_id, token, until })) if parts.get(2) == Some(&token.as_str()) && until > std::time::Instant::now() => {
                self.answer(&cb.id, Some("Рассылка начата.")).await;
                self.launch_broadcast(chat, actor, BroadcastPayload::Copy { from_chat, message_id }, "message").await;
            }
            ("cancel", _) => {
                self.answer(&cb.id, Some("Отменено.")).await;
                self.send(chat, "Рассылка отменена.", None).await;
            }
            _ => self.answer(&cb.id, Some("Черновик устарел. Начните заново: /broadcast")).await,
        }
    }

    /// Рассылка в фоне: бот продолжает отвечать; по окончании владельцу приходит итог.
    async fn launch_broadcast(&self, chat: &str, actor: &AuthUser, payload: BroadcastPayload, kind: &'static str) {
        use std::sync::atomic::Ordering;
        if self.broadcasting.swap(true, Ordering::SeqCst) {
            self.send(chat, "⛔ Уже идёт рассылка — дождитесь её итога.", None).await;
            return;
        }
        let own = actor.telegram_id;
        let recipients = match self.db(move |s| s.broadcast_recipients(own)).await {
            Ok(r) => r,
            Err(e) => {
                self.broadcasting.store(false, Ordering::SeqCst);
                tracing::error!("Broadcast recipients: {e}");
                self.send(chat, "⛔ Не удалось получить список получателей.", None).await;
                return;
            }
        };
        self.send(chat, &format!("📤 Отправляю {} получателям…", recipients.len()), None).await;
        let (bot, identity, flag, chat, aid) = (self.bot.clone(), self.identity.clone(), self.broadcasting.clone(), chat.to_string(), actor.id);
        let pause = if cfg!(test) || self.config.telegram_api_base.starts_with("http://127.") { Duration::from_millis(1) } else { Duration::from_millis(35) };
        tokio::spawn(async move {
            let id2 = identity.clone();
            let report = deliver(&bot, &identity, &recipients, &payload, pause).await;
            flag.store(false, Ordering::SeqCst);
            let details = format!("{kind}: {} of {}, failed {}, unreachable {}", report.delivered, report.total, report.failed, report.unreachable);
            let _ = id2.run(move |s| s.add_audit(Some(aid), "bot.broadcast", None, Some(&details))).await;
            let text = format!(
                "✅ <b>Рассылка завершена</b>\n\nДоставлено: <b>{}</b> из {}\nНе доставлено: <b>{}</b>{}",
                report.delivered,
                report.total,
                report.failed,
                if report.unreachable > 0 { format!(" (из них бот заблокирован или аккаунт удалён: {})", report.unreachable) } else { String::new() }
            );
            let _ = bot.send_html(&chat, &text, None, None, None).await;
        });
    }
}

fn short_time(iso: &str) -> String {
    iso.get(..16).map(|s| s.replace('T', " ")).unwrap_or_else(|| iso.to_string())
}
