//! Оформление бота: единый чёрно-белый набор значков, заголовки, кнопки, экранирование.
//!
//! Значки — собственный адаптивный набор анимированных кастомных эмодзи (TGS)
//! `editorhelper_icons_by_<бот>` (tools/telegram-emoji/motion: многослойные анимации на
//! геометрии Lucide, ISC). Telegram перекрашивает их в цвет текста. ID лежат в emoji.json
//! (опубликованы и проверены через Bot API: getStickerSet и getCustomEmojiStickers); свой
//! бот — свой набор: `TELEGRAM_EMOJI_FILE` с его ID.
//!
//! Кастомные эмодзи бот может использовать, только если у владельца бота Telegram
//! Premium (или куплен юзернейм на Fragment). Проверяется по факту: Telegram возвращает
//! отправленное сообщение, и если в нём не осталось сущностей custom_emoji (или у кнопок
//! нет icon_custom_emoji_id), оформление переходит на запасные текстовые символы.
//! `TELEGRAM_CUSTOM_EMOJI=off|on|auto` (по умолчанию auto) — принудительно.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};

use serde_json::{json, Value};

/// Значки: имя → (запасной символ в тексте, запасной символ на кнопке).
/// Запасные — монохромные текстовые символы, а не цветные эмодзи.
const FALLBACK: &[(&str, &str)] = &[
    ("logo", "◆"),
    ("sparkles", "✦"),
    ("support", "◎"),
    ("ticket", "#"),
    ("new_ticket", "+"),
    ("my_tickets", "≡"),
    ("faq", "?"),
    ("download", "↓"),
    ("update", "↑"),
    ("success", "✓"),
    ("error", "✕"),
    ("warning", "!"),
    ("info", "i"),
    ("back", "←"),
    ("settings", "⚙︎"),
    ("auth", "⚿"),
    ("lock", "⚿"),
    ("subscription", "✓"),
    ("user", "•"),
    ("users", "•"),
    ("devices", "▭"),
    ("close", "✕"),
    ("done", "✓"),
    ("security", "◈"),
    ("loading", "◌"),
    ("message", "✉︎"),
    ("inbox", "▤"),
    ("key", "⚿"),
    ("send", "➤"),
    ("list", "≡"),
    ("paperclip", "⌁"),
    ("reopen", "↺"),
    ("reply", "↩︎"),
    ("staff", "◎"),
    ("note", "✎"),
    ("take", "→"),
    ("transfer", "⇄"),
    ("status", "≡"),
    ("clock", "◷"),
    ("attachment", "⌁"),
    ("audit", "≡"),
    ("search", "⌕"),
    ("ban", "⊘"),
    ("menu", "▦"),
    ("refresh", "↻"),
    ("install", "▣"),
    ("plugin", "▣"),
    ("bug", "!"),
    ("other", "…"),
    ("cancel", "✕"),
    ("mail", "→"),
];

/// Цветные эмодзи из прежних текстов бота → значки набора.
const LEGACY: &[(&str, &str)] = &[
    ("✅", "success"),
    ("⛔", "error"),
    ("🚫", "ban"),
    ("📱", "devices"),
    ("🔓", "lock"),
    ("⭐", "subscription"),
    ("🧪", "sparkles"),
    ("📢", "mail"),
    ("👤", "user"),
    ("👥", "users"),
    ("🔎", "search"),
    ("📋", "audit"),
    ("🔄", "refresh"),
];

const UNKNOWN: u8 = 0;
const ON: u8 = 1;
const OFF: u8 = 2;

#[derive(Clone, Debug)]
pub struct Icon {
    pub id: String,
    pub emoji: String,
}

pub struct Theme {
    icons: HashMap<String, Icon>,
    /// Кастомные эмодзи в тексте / на кнопках: ещё не ясно, работают, не работают.
    text: AtomicU8,
    buttons: AtomicU8,
}

/// Экранирование для HTML-разметки Telegram: всё, что пришло от людей и из данных.
pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

impl Theme {
    /// `mode`: auto (по факту), on (всегда кастомные), off (только запасные символы).
    pub fn new(icons: HashMap<String, Icon>, mode: &str) -> Theme {
        let start = match mode.trim().to_lowercase().as_str() {
            "off" | "false" | "0" => OFF,
            "on" | "true" | "1" => ON,
            _ => UNKNOWN,
        };
        let start = if icons.is_empty() { OFF } else { start };
        Theme { icons, text: AtomicU8::new(start), buttons: AtomicU8::new(start) }
    }

    /// Набор из встроенного emoji.json или из файла `TELEGRAM_EMOJI_FILE`.
    pub fn load(file: Option<&std::path::Path>, mode: &str) -> Theme {
        let text = file.and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_else(|| include_str!("emoji.json").to_string());
        let icons = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v.get("icons").and_then(|i| i.as_object()).cloned())
            .map(|m| {
                m.into_iter()
                    .filter_map(|(k, v)| {
                        let id = v.get("id")?.as_str()?.to_string();
                        let emoji = v.get("emoji")?.as_str()?.to_string();
                        // ID — только цифры: в разметку попадает как есть
                        id.chars().all(|c| c.is_ascii_digit()).then_some((k, Icon { id, emoji }))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Theme::new(icons, mode)
    }

    /// Без кастомных эмодзи (тесты, свой бот без набора).
    pub fn without_custom() -> Theme {
        Theme::new(HashMap::new(), "off")
    }

    fn fallback(name: &str) -> &'static str {
        FALLBACK.iter().find(|(n, _)| *n == name).map(|(_, f)| *f).unwrap_or("•")
    }

    pub fn custom_text(&self) -> bool {
        self.text.load(Ordering::Relaxed) != OFF
    }

    pub fn custom_buttons(&self) -> bool {
        self.buttons.load(Ordering::Relaxed) != OFF
    }

    /// Значок в тексте (HTML).
    pub fn icon(&self, name: &str) -> String {
        match self.icons.get(name).filter(|_| self.custom_text()) {
            Some(i) => format!("<tg-emoji emoji-id=\"{}\">{}</tg-emoji>", i.id, escape(&i.emoji)),
            None => Theme::fallback(name).to_string(),
        }
    }

    /// Заголовок сообщения: значок и жирный текст (текст экранируется).
    pub fn title(&self, icon: &str, text: &str) -> String {
        format!("{} <b>{}</b>", self.icon(icon), escape(text))
    }

    /// Кнопка с действием. Подпись всегда читается сама по себе; значок — кастомный
    /// эмодзи перед ней или, если он недоступен, текстовый символ.
    pub fn button(&self, icon: &str, label: &str, data: &str) -> Value {
        self.decorate(json!({ "text": label, "callback_data": data }), icon)
    }

    pub fn url_button(&self, icon: &str, label: &str, url: &str) -> Value {
        self.decorate(json!({ "text": label, "url": url }), icon)
    }

    fn decorate(&self, mut b: Value, icon: &str) -> Value {
        match self.icons.get(icon).filter(|_| self.custom_buttons()) {
            Some(i) => b["icon_custom_emoji_id"] = json!(i.id),
            None if !icon.is_empty() => {
                let label = b["text"].as_str().unwrap_or_default().to_string();
                b["text"] = json!(format!("{} {label}", Theme::fallback(icon)));
            }
            None => {}
        }
        b
    }

    pub fn keyboard(rows: Vec<Vec<Value>>) -> Value {
        json!({ "inline_keyboard": rows })
    }

    /// Разбор того, что Telegram вернул на отправку: остались ли кастомные эмодзи.
    /// Первый же ответ решает: если Premium у владельца нет, дальше — запасные символы.
    pub fn observe(&self, sent_html: &str, markup: Option<&Value>, message: &crate::telegram::bot_api::TgMessage) {
        if sent_html.contains("<tg-emoji") && self.text.load(Ordering::Relaxed) == UNKNOWN {
            let kept = message.entities.iter().any(|e| e.get("type").and_then(|t| t.as_str()) == Some("custom_emoji"));
            self.text.store(if kept { ON } else { OFF }, Ordering::Relaxed);
            if !kept {
                tracing::warn!("Telegram убрал кастомные эмодзи из сообщения бота: у владельца бота нет Telegram Premium (или юзернейма с Fragment). Оформление переходит на текстовые символы.");
            }
        }
        let sent_icons = markup.is_some_and(|m| m.to_string().contains("icon_custom_emoji_id"));
        if sent_icons && self.buttons.load(Ordering::Relaxed) == UNKNOWN {
            let kept = message.reply_markup.as_ref().is_some_and(|m| m.to_string().contains("icon_custom_emoji_id"));
            self.buttons.store(if kept { ON } else { OFF }, Ordering::Relaxed);
            if !kept {
                tracing::warn!("Значки на кнопках недоступны боту (нужен Telegram Premium у владельца): кнопки — с текстовыми символами.");
            }
        }
    }

    /// Обычный текст старых экранов бота → HTML: экранирование и цветные эмодзи-пометки
    /// (✅, ⛔, 📱…) заменяются значками набора.
    pub fn plain(&self, text: &str) -> String {
        let mut html = escape(text);
        for (emoji, icon) in LEGACY {
            if html.contains(emoji) {
                html = html.replace(emoji, &self.icon(icon));
            }
        }
        html
    }

    /// Клавиатура старых экранов: эмодзи в начале подписи → значок кнопки.
    pub fn restyle(&self, markup: &Value) -> Value {
        let mut m = markup.clone();
        let Some(rows) = m.get_mut("inline_keyboard").and_then(|r| r.as_array_mut()) else { return m };
        for b in rows.iter_mut().filter_map(|r| r.as_array_mut()).flatten() {
            if b.get("icon_custom_emoji_id").is_some() {
                continue;
            }
            let text = b["text"].as_str().unwrap_or_default().to_string();
            if let Some((emoji, icon)) = LEGACY.iter().find(|(e, _)| text.starts_with(e)) {
                let label = text[emoji.len()..].trim_start().to_string();
                b["text"] = json!(label);
                *b = self.decorate(b.take(), icon);
            }
        }
        m
    }

    /// Ошибка Telegram из-за значков (запрещены для бота) — дальше без них.
    pub fn reject_custom(&self, error: &str) -> bool {
        let e = error.to_lowercase();
        if e.contains("custom_emoji") || e.contains("custom emoji") || e.contains("icon") || e.contains("document_invalid") {
            self.text.store(OFF, Ordering::Relaxed);
            self.buttons.store(OFF, Ordering::Relaxed);
            tracing::warn!("Telegram отклонил кастомные эмодзи ({error}): оформление переходит на текстовые символы.");
            return true;
        }
        false
    }
}

tokio::task_local! {
    /// Сообщение, на кнопку которого нажали: экраны меню перерисовывают его, а не шлют новое.
    pub static ORIGIN: Option<(i64, i64)>;
}

/// Смысловой блок: цитата с полосой слева.
pub fn quote(lines: &[String]) -> String {
    format!("<blockquote>{}</blockquote>", lines.join("\n"))
}

/// Длинный блок, который раскрывается по нажатию.
pub fn quote_more(lines: &[String]) -> String {
    format!("<blockquote expandable>{}</blockquote>", lines.join("\n"))
}

impl Theme {
    /// Заголовок экрана и необязательная строка-подзаголовок курсивом.
    pub fn header(&self, icon: &str, title: &str, subtitle: Option<&str>) -> String {
        match subtitle {
            Some(s) => format!("{}\n<i>{}</i>", self.title(icon, title), escape(s)),
            None => self.title(icon, title),
        }
    }

    /// Строка блока «значок · подпись — значение» (значение — готовый HTML).
    pub fn row(&self, icon: &str, label: &str, value_html: &str) -> String {
        format!("{} {} — {value_html}", self.icon(icon), escape(label))
    }

    /// Строка блока «значок · жирное название — пояснение».
    pub fn item(&self, icon: &str, name: &str, text: &str) -> String {
        format!("{} <b>{}</b> — {}", self.icon(icon), escape(name), escape(text))
    }
}

/// Экран: перерисовывает сообщение с нажатой кнопкой, если оно есть, иначе отправляет новое.
pub async fn screen(
    bot: &crate::telegram::bot_api::BotApi,
    theme: &Theme,
    chat: i64,
    html: &str,
    markup: Option<Value>,
) -> Result<(), String> {
    let origin = ORIGIN.try_with(|o| *o).ok().flatten();
    if let Some((_, message)) = origin.filter(|(c, _)| *c == chat) {
        match bot.edit_html(&chat.to_string(), message, html, markup.clone()).await {
            Ok(()) => return Ok(()),
            Err(e) if theme.reject_custom(&e.0) => {
                if bot.edit_html(&chat.to_string(), message, &strip_custom(html), markup.as_ref().map(strip_icons)).await.is_ok() {
                    return Ok(());
                }
            }
            // Сообщение с вложением или слишком старое — просто новое сообщение
            Err(_) => {}
        }
    }
    send(bot, theme, chat, html, markup, None, None).await.map(|_| ())
}

/// Отправка с оформлением. Если Telegram отказал из-за значков — повтор без них.
pub async fn send(
    bot: &crate::telegram::bot_api::BotApi,
    theme: &Theme,
    chat: i64,
    html: &str,
    markup: Option<Value>,
    thread: Option<i64>,
    reply_to: Option<i64>,
) -> Result<crate::telegram::bot_api::TgMessage, String> {
    let chat_s = chat.to_string();
    match bot.send_html(&chat_s, html, markup.clone(), thread, reply_to).await {
        Ok(m) => {
            theme.observe(html, markup.as_ref(), &m);
            Ok(m)
        }
        Err(e) if (html.contains("<tg-emoji") || markup.as_ref().is_some_and(|m| m.to_string().contains("icon_custom_emoji_id"))) && theme.reject_custom(&e.0) => {
            bot.send_html(&chat_s, &strip_custom(html), markup.map(|m| strip_icons(&m)), thread, reply_to).await.map_err(|e| e.0)
        }
        Err(e) => Err(e.0),
    }
}

/// Без кастомных эмодзи: внутри тега остаётся обычный эмодзи-заменитель.
pub fn strip_custom(html: &str) -> String {
    let re = regex::Regex::new(r#"<tg-emoji emoji-id="\d+">([^<]*)</tg-emoji>"#).expect("regex");
    re.replace_all(html, "$1").into_owned()
}

pub fn strip_icons(markup: &Value) -> Value {
    let mut m = markup.clone();
    if let Some(rows) = m.get_mut("inline_keyboard").and_then(|r| r.as_array_mut()) {
        for b in rows.iter_mut().filter_map(|r| r.as_array_mut()).flatten() {
            if let Some(o) = b.as_object_mut() {
                o.remove("icon_custom_emoji_id");
            }
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telegram::bot_api::TgMessage;

    fn theme() -> Theme {
        Theme::load(None, "auto")
    }

    #[test]
    fn bundled_set_has_every_icon_and_digit_ids() {
        let t = theme();
        for (name, _) in FALLBACK {
            assert!(t.icons.contains_key(*name), "нет значка {name} в emoji.json");
        }
        assert!(t.icon("support").starts_with("<tg-emoji emoji-id=\""));
    }

    #[test]
    fn escape_and_titles() {
        let t = Theme::without_custom();
        assert_eq!(escape("<b>&\"x\""), "&lt;b&gt;&amp;&quot;x&quot;");
        assert_eq!(t.title("success", "Готово <ok>"), "✓ <b>Готово &lt;ok&gt;</b>");
        assert_eq!(t.button("back", "Назад", "m")["text"], "← Назад");
    }

    /// Нет Premium у владельца: Telegram возвращает сообщение без custom_emoji — дальше символы.
    #[test]
    fn falls_back_when_telegram_drops_custom_emoji() {
        let t = theme();
        let html = t.icon("success");
        let kb = Theme::keyboard(vec![vec![t.button("back", "Назад", "m")]]);
        assert!(kb.to_string().contains("icon_custom_emoji_id"));
        t.observe(&html, Some(&kb), &TgMessage::default());
        assert_eq!(t.icon("success"), "✓");
        assert_eq!(t.button("back", "Назад", "m")["text"], "← Назад");
        // А если сущности дошли — остаются кастомные
        let t = theme();
        let msg = TgMessage {
            entities: vec![json!({ "type": "custom_emoji", "offset": 0, "length": 2, "custom_emoji_id": "1" })],
            reply_markup: Some(kb.clone()),
            ..Default::default()
        };
        t.observe(&html, Some(&kb), &msg);
        assert!(t.icon("success").starts_with("<tg-emoji"));
        assert!(t.button("back", "Назад", "m").get("icon_custom_emoji_id").is_some());
    }
}
