//! Сервер и разбор постов пишут тексты по-русски. В английском интерфейсе они
//! переводятся по готовой таблице `remote_en.json`; машинного перевода нет, незнакомая
//! фраза остаётся как есть. Ключ с `{}` — шаблон: подставленные части переводятся тем же
//! способом.

use std::collections::HashMap;
use std::sync::OnceLock;

use regex::Regex;

struct Pattern {
    source: String,
    /// самый длинный постоянный кусок: без него шаблон не подходит
    anchor: String,
    english: String,
    regex: OnceLock<Option<Regex>>,
}

struct Memory {
    exact: HashMap<String, String>,
    patterns: Vec<Pattern>,
}

fn memory() -> &'static Memory {
    static M: OnceLock<Memory> = OnceLock::new();
    M.get_or_init(|| {
        let all: HashMap<String, String> = serde_json::from_str(include_str!("remote_en.json")).unwrap_or_default();
        let mut exact = HashMap::new();
        let mut patterns = Vec::new();
        for (ru, en) in all {
            if ru.contains("{}") {
                let anchor = ru.split("{}").max_by_key(|p| p.chars().count()).unwrap_or_default().to_string();
                patterns.push(Pattern { source: ru, anchor, english: en, regex: OnceLock::new() });
            } else {
                exact.insert(ru, en);
            }
        }
        // более конкретный шаблон пробуется раньше
        patterns.sort_by(|a, b| literal_len(&b.source).cmp(&literal_len(&a.source)).then_with(|| a.source.cmp(&b.source)));
        Memory { exact, patterns }
    })
}

fn literal_len(pattern: &str) -> usize {
    pattern.split("{}").map(|p| p.chars().count()).sum()
}

impl Pattern {
    fn regex(&self) -> Option<&Regex> {
        self.regex
            .get_or_init(|| {
                let body = self.source.split("{}").map(regex::escape).collect::<Vec<_>>().join("(.*?)");
                Regex::new(&format!("(?s)^{body}$")).ok()
            })
            .as_ref()
    }
}

pub fn has_cyrillic(text: &str) -> bool {
    text.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c))
}

/// `{}` по порядку, `{1}` — по номеру (с нуля).
fn fill(template: &str, args: &[String]) -> String {
    let mut out = String::new();
    let mut next = 0;
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let Some(close) = rest[open..].find('}') else { break };
        let index = match &rest[open + 1..open + close] {
            "" => {
                next += 1;
                Some(next - 1)
            }
            n => n.parse::<usize>().ok(),
        };
        match index.and_then(|i| args.get(i)) {
            Some(a) => out.push_str(a),
            None => out.push_str(&rest[open..=open + close]),
        }
        rest = &rest[open + close + 1..];
    }
    out.push_str(rest);
    out
}

fn translate(text: &str, depth: u8) -> String {
    let clean = text.trim();
    if !has_cyrillic(clean) || depth > 4 {
        return text.to_string();
    }
    // пробелы по краям — часть окружающей фразы: «(a, b и ещё 3)»
    let lead = &text[..text.len() - text.trim_start().len()];
    let tail = &text[text.trim_end().len()..];
    match known(clean, depth) {
        Some(en) => format!("{lead}{en}{tail}"),
        None => text.to_string(),
    }
}

fn known(clean: &str, depth: u8) -> Option<String> {
    let m = memory();
    if let Some(en) = m.exact.get(clean) {
        return Some(en.clone());
    }
    for p in m.patterns.iter().filter(|p| clean.contains(p.anchor.as_str())) {
        if let Some(c) = p.regex().and_then(|r| r.captures(clean)) {
            let args: Vec<String> = c.iter().skip(1).map(|g| translate(g.map(|g| g.as_str()).unwrap_or_default(), depth + 1)).collect();
            return Some(fill(&p.english, &args));
        }
    }
    clean.contains('\n').then(|| clean.split('\n').map(|line| translate(line, depth + 1)).collect::<Vec<_>>().join("\n"))
}

/// Английский текст для фразы сервера; незнакомая возвращается без изменений.
pub fn english(text: &str) -> String {
    translate(text, 0)
}

/// Текст сервера на языке интерфейса.
pub fn localize(text: &str) -> String {
    if crate::lang::english() {
        english(text)
    } else {
        text.to_string()
    }
}

/// Знает ли таблица фразу или шаблон с `{}` (для проверки покрытия).
pub fn knows(key: &str) -> bool {
    let m = memory();
    m.exact.contains_key(key) || m.patterns.iter().any(|p| p.source == key)
}

/// Все пары таблицы: проверка, что в английской части нет русского.
pub fn entries() -> Vec<(&'static str, &'static str)> {
    let m = memory();
    m.exact.iter().map(|(k, v)| (k.as_str(), v.as_str())).chain(m.patterns.iter().map(|p| (p.source.as_str(), p.english.as_str()))).collect()
}
