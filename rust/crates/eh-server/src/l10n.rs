//! Английские тексты карточек каталога.
//!
//! Основные поля карточки владелец пишет по-русски, английские лежат рядом, в `en`.
//! Перевод берётся из двух мест: вписанное владельцем в редакторе карточки и память
//! переводов `l10n_en.json` — готовые английские фразы, из которых текст собирается
//! построчно. Машинного перевода нет: фразы, которой нет в памяти, перевода не получает,
//! и карточка попадает в список «нет перевода» (`status`), а не считается переведённой.

use std::collections::HashMap;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::storage::{OwnerMarks, ResourceRecord, ResourceTexts};

#[derive(Deserialize, Default)]
#[serde(default)]
struct Memory {
    /// Фразы и абзацы описаний.
    texts: HashMap<String, String>,
    /// Короткие названия: теги, категории, подписи ссылок.
    terms: HashMap<String, String>,
}

static MEMORY: LazyLock<Memory> = LazyLock::new(|| {
    let raw: Memory = serde_json::from_str(include_str!("l10n_en.json")).expect("valid translation memory");
    Memory { texts: raw.texts.into_iter().map(|(k, v)| (squeeze(&k), v)).collect(), terms: raw.terms.into_iter().map(|(k, v)| (k.trim().to_lowercase(), v)).collect() }
});

/// Подписи разделов описания.
const LABELS: &[(&str, &str)] = &[
    ("Основные возможности", "Key features"),
    ("Возможности", "Features"),
    ("Версия", "Version"),
    ("Версии", "Versions"),
    ("Разработчик", "Developer"),
    ("Платформа", "Platform"),
    ("Совместимость", "Compatibility"),
    ("Требования", "Requirements"),
    ("Установка", "Installation"),
    ("Удаление", "Removal"),
    ("Внимание", "Warning"),
    ("Лицензия", "License"),
];

pub fn has_cyrillic(s: &str) -> bool {
    s.chars().any(|c| matches!(c, '\u{0400}'..='\u{04FF}'))
}

fn squeeze(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn known(ru: &str) -> Option<String> {
    MEMORY.texts.get(&squeeze(ru)).cloned()
}

/// Название из словаря: тег, категория, подпись ссылки, автор.
pub fn term(ru: &str) -> Option<String> {
    let ru = ru.trim();
    if !has_cyrillic(ru) {
        return Some(ru.to_string());
    }
    MEMORY.terms.get(&ru.to_lowercase()).cloned().or_else(|| joined(ru))
}

/// «Zack Lovatt и Rendertom», «1.5, 3.6 и 4.0»: кириллица только в служебных словах.
fn joined(ru: &str) -> Option<String> {
    let en = ru.replace(" и ", " and ").replace("в том числе", "including").replace("не указана", "not specified");
    (!has_cyrillic(&en)).then_some(en)
}

/// Первая буква строчная, если слово не сокращение и не название («GPU», «H.264»).
fn lower_first(s: &str) -> String {
    let word = s.split_whitespace().next().unwrap_or("");
    let plain = word.chars().skip(1).all(|c| c.is_lowercase() || matches!(c, ',' | ':' | ';' | '-' | '\''));
    let mut chars = s.chars();
    match chars.next() {
        Some(first) if plain => first.to_lowercase().collect::<String>() + chars.as_str(),
        _ => s.to_string(),
    }
}

fn upper_first(s: &str) -> String {
    let mut chars = s.chars();
    chars.next().map(|f| f.to_uppercase().collect::<String>() + chars.as_str()).unwrap_or_default()
}

/// Фраза целиком; не нашлась — по предложениям (все должны быть в памяти).
fn phrase(ru: &str) -> Option<String> {
    let ru = ru.trim();
    if !has_cyrillic(ru) {
        return Some(ru.to_string());
    }
    if let Some(en) = known(ru) {
        return Some(en);
    }
    // то же с заглавной буквы: генератор описания ставит краткое описание после названия
    let capital = upper_first(ru);
    if capital != ru {
        if let Some(en) = known(&capital) {
            return Some(lower_first(&en));
        }
    }
    let parts = sentences(ru);
    if parts.len() < 2 {
        return None;
    }
    parts.iter().map(|p| if has_cyrillic(p) { known(p) } else { Some(p.to_string()) }).collect::<Option<Vec<_>>>().map(|v| v.join(" "))
}

/// Предложения: точка, «!» или «?», пробел и заглавная буква.
fn sentences(text: &str) -> Vec<&str> {
    let mut out = vec![];
    let mut start = 0;
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    for w in chars.windows(3) {
        let [(_, a), (_, b), (next, c)] = [w[0], w[1], w[2]];
        if matches!(a, '.' | '!' | '?') && b == ' ' && c.is_uppercase() {
            out.push(text[start..next].trim());
            start = next;
        }
    }
    out.push(text[start..].trim());
    out.retain(|s| !s.is_empty());
    out
}

fn label(ru: &str) -> Option<String> {
    if !has_cyrillic(ru) {
        return Some(ru.to_string());
    }
    LABELS.iter().find(|(r, _)| r.eq_ignore_ascii_case(ru) || *r == ru).map(|(_, e)| e.to_string()).or_else(|| term(ru))
}

/// Строка полного описания.
fn line(ru: &str) -> Option<String> {
    let text = ru.trim_end();
    if !has_cyrillic(text) {
        return Some(text.to_string());
    }
    if let Some(en) = known(text) {
        return Some(en);
    }
    for bullet in ["- ", "• ", "* "] {
        if let Some(rest) = text.strip_prefix(bullet) {
            return phrase(rest).map(|en| format!("{bullet}{en}"));
        }
    }
    // «**Подпись:** значение»
    if let Some((name, rest)) = text.strip_prefix("**").and_then(|r| r.split_once(":**")) {
        let name_en = label(name)?;
        let rest = rest.trim();
        if rest.is_empty() {
            return Some(format!("**{name_en}:**"));
        }
        let value = match name {
            "Версия" | "Версии" | "Разработчик" => known(rest).or_else(|| joined(rest)),
            _ => phrase(rest),
        }?;
        return Some(format!("**{name_en}:** {value}"));
    }
    // «**Название** — продолжение»
    if let Some((title, rest)) = text.strip_prefix("**").and_then(|r| r.split_once("** — ")) {
        if !has_cyrillic(title) {
            return phrase(rest).map(|en| format!("**{title}** — {en}"));
        }
    }
    phrase(text)
}

/// Краткое описание.
pub fn short(ru: &str) -> Option<String> {
    phrase(ru)
}

/// Полное описание; Err — строки, которых нет в памяти переводов.
pub fn long(ru: &str) -> Result<String, Vec<String>> {
    let mut out = vec![];
    let mut unknown = vec![];
    for l in ru.replace("\r\n", "\n").split('\n') {
        match line(l) {
            Some(en) => out.push(en),
            None => unknown.push(l.trim().to_string()),
        }
    }
    if unknown.is_empty() {
        Ok(out.join("\n"))
    } else {
        Err(unknown)
    }
}

/// Теги по словарю; «Свечение» и «Glow» дают один тег.
pub fn tags(ru: &[String]) -> Option<Vec<String>> {
    let mut out: Vec<String> = vec![];
    for tag in ru {
        let en = term(tag)?;
        if !out.iter().any(|t| t.eq_ignore_ascii_case(&en)) {
            out.push(en);
        }
    }
    Some(out)
}

/// Отпечаток русского текста, к которому владелец вписал перевод.
fn mark(ru: &str) -> String {
    hex::encode(&Sha256::digest(ru.trim().as_bytes())[..8])
}

/// Поля карточки с переводом: имя, русский текст, английский, отметка владельца.
struct Field<'a> {
    name: &'static str,
    ru: String,
    en: &'a mut String,
    owner: &'a mut Option<String>,
}

const TAG_SEPARATOR: &str = "\u{1f}";

/// Тексты карточки в одном виде: необязательные поля — пустой строкой, теги — одной строкой.
struct Flat {
    description: String,
    long_description: String,
    category: String,
    author: String,
    tags: String,
    owner: OwnerMarks,
}

impl Flat {
    fn of(t: &ResourceTexts) -> Flat {
        Flat {
            description: t.description.trim().to_string(),
            long_description: t.long_description.as_deref().unwrap_or("").trim().to_string(),
            category: t.category.trim().to_string(),
            author: t.author.as_deref().unwrap_or("").trim().to_string(),
            tags: t.tags.iter().map(|t| t.trim()).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(TAG_SEPARATOR),
            owner: t.owner.clone(),
        }
    }

    fn fields(&mut self, r: &ResourceRecord) -> [Field<'_>; 5] {
        [
            Field { name: "description", ru: r.description.clone(), en: &mut self.description, owner: &mut self.owner.description },
            Field { name: "longDescription", ru: r.long_description.clone().unwrap_or_default(), en: &mut self.long_description, owner: &mut self.owner.long_description },
            Field { name: "category", ru: r.category.clone(), en: &mut self.category, owner: &mut self.owner.category },
            Field { name: "author", ru: r.author.clone().unwrap_or_default(), en: &mut self.author, owner: &mut self.owner.author },
            Field { name: "tags", ru: r.tags.join(TAG_SEPARATOR), en: &mut self.tags, owner: &mut self.owner.tags },
        ]
    }

    fn into_texts(self) -> Option<ResourceTexts> {
        let texts = ResourceTexts {
            description: self.description,
            long_description: Some(self.long_description).filter(|s| !s.is_empty()),
            category: self.category,
            author: Some(self.author).filter(|s| !s.is_empty()),
            tags: self.tags.split(TAG_SEPARATOR).filter(|t| !t.is_empty()).map(str::to_string).collect(),
            owner: self.owner,
        };
        (texts != ResourceTexts::default()).then_some(texts)
    }
}

/// Перевод поля из памяти переводов.
fn automatic(name: &str, ru: &str) -> Option<String> {
    match name {
        "description" => short(ru),
        "longDescription" => long(ru).ok(),
        "tags" => tags(&ru.split(TAG_SEPARATOR).map(str::to_string).collect::<Vec<_>>()).map(|t| t.join(TAG_SEPARATOR)),
        _ => term(ru),
    }
}

/// Чего не хватает английской версии карточки.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// Поля с русским текстом без английского.
    pub missing: Vec<&'static str>,
    /// Поля, где русский текст изменился после того, как владелец вписал перевод.
    pub stale: Vec<&'static str>,
}

impl Status {
    pub fn ok(&self) -> bool {
        self.missing.is_empty() && self.stale.is_empty()
    }
}

pub fn status(r: &ResourceRecord) -> Status {
    let mut flat = Flat::of(&r.en.clone().unwrap_or_default());
    let mut out = Status::default();
    for f in flat.fields(r) {
        if !has_cyrillic(&f.ru) {
            continue;
        }
        if f.en.is_empty() {
            out.missing.push(f.name);
        } else if f.owner.as_ref().is_some_and(|m| *m != mark(&f.ru)) {
            out.stale.push(f.name);
        }
    }
    if r.links.iter().any(|l| has_cyrillic(&l.label) && l.label_en.as_deref().unwrap_or("").trim().is_empty()) {
        out.missing.push("links");
    }
    out
}

/// Английские тексты карточки из памяти переводов. Вписанное владельцем не заменяется;
/// автоматический перевод идёт за русским текстом, а без фразы в памяти поле остаётся
/// пустым: старый перевод к новому тексту не подставляется. true — карточка изменилась.
pub fn fill(r: &mut ResourceRecord) -> bool {
    let before = (r.en.clone(), r.links.clone());
    let mut flat = Flat::of(&r.en.clone().unwrap_or_default());
    for f in flat.fields(r) {
        if !has_cyrillic(&f.ru) {
            // переводить нечего: клиент покажет основное поле
            f.en.clear();
            *f.owner = None;
        } else if f.owner.is_none() || f.en.is_empty() {
            *f.en = automatic(f.name, &f.ru).unwrap_or_default();
            *f.owner = None;
        }
    }
    for link in &mut r.links {
        if !has_cyrillic(&link.label) {
            link.label_en = None;
        } else if link.label_en.as_deref().unwrap_or("").trim().is_empty() {
            link.label_en = term(&link.label);
        }
    }
    r.en = flat.into_texts();
    before != (r.en.clone(), r.links.clone())
}

/// Английские тексты из редактора карточки. Поле, которое владелец не трогал, остаётся
/// как было; стёртое возвращается к памяти переводов; изменённое считается вписанным
/// владельцем и привязывается к нынешнему русскому тексту.
pub fn accept(r: &mut ResourceRecord, input: &ResourceTexts) {
    let mut flat = Flat::of(&r.en.clone().unwrap_or_default());
    let mut given = Flat::of(input);
    let record = r.clone();
    for (f, g) in flat.fields(&record).into_iter().zip(given.fields(&record)) {
        if *g.en == *f.en {
            continue;
        }
        let own = !g.en.is_empty() && automatic(f.name, &f.ru).as_deref() != Some(g.en.as_str());
        *f.en = g.en.clone();
        *f.owner = own.then(|| mark(&f.ru));
    }
    r.en = flat.into_texts();
    fill(r);
}

/// Фразы карточки, которых нет в памяти переводов (для проверки каталога).
pub fn unknown(r: &ResourceRecord) -> Vec<String> {
    let mut out = vec![];
    if short(&r.description).is_none() {
        out.push(r.description.trim().to_string());
    }
    if let Some(Err(lines)) = r.long_description.as_deref().map(long) {
        out.extend(lines);
    }
    for word in r.tags.iter().chain([&r.category]).chain(r.author.iter()).chain(r.links.iter().map(|l| &l.label)) {
        if term(word).is_none() {
            out.push(word.trim().to_string());
        }
    }
    out
}
