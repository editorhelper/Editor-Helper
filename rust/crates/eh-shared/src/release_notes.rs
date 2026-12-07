//! Описание релиза на двух языках в одном тексте — теле GitHub Release.
//!
//! Строка `<!-- en -->` начинает английскую часть, `<!-- ru -->` — русскую; текст до первой
//! метки русский. На странице релиза метки не видны. Без меток текст один на оба языка.

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReleaseNotes {
    pub ru: String,
    pub en: String,
}

impl ReleaseNotes {
    pub fn parse(body: &str) -> Self {
        let (mut ru, mut en) = (Vec::new(), Vec::new());
        let mut english = false;
        for line in body.lines() {
            match marker(line) {
                Some(lang) => english = lang,
                None if english => en.push(line),
                None => ru.push(line),
            }
        }
        Self { ru: tidy(&ru), en: tidy(&en) }
    }

    /// Текст на языке интерфейса; если на нём ничего не написано — на другом.
    pub fn pick(&self, english: bool) -> &str {
        let (own, other) = if english { (&self.en, &self.ru) } else { (&self.ru, &self.en) };
        if own.is_empty() {
            other
        } else {
            own
        }
    }
}

/// `Some(true)` — метка английской части, `Some(false)` — русской.
fn marker(line: &str) -> Option<bool> {
    let inner = line.trim().strip_prefix("<!--")?.strip_suffix("-->")?.trim();
    if inner.eq_ignore_ascii_case("en") {
        Some(true)
    } else if inner.eq_ignore_ascii_case("ru") {
        Some(false)
    } else {
        None
    }
}

/// Пустые строки и черта-разделитель по краям части относятся к оформлению страницы релиза.
fn tidy(lines: &[&str]) -> String {
    let edge = |l: &&str| {
        let l = l.trim();
        l.is_empty() || (l.len() >= 3 && ["-", "*", "_"].iter().any(|c| l.replace(c, "").is_empty()))
    };
    let Some(start) = lines.iter().position(|l| !edge(l)) else { return String::new() };
    let end = lines.iter().rposition(|l| !edge(l)).unwrap_or(start);
    lines[start..=end].iter().map(|l| l.trim_end()).collect::<Vec<_>>().join("\n")
}
