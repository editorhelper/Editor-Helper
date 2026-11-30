//! Форматирование для интерфейса (как Ui/Format.cs): культура en-US задана явно,
//! чтобы вид не зависел от системной локали.

/// Размер файла: «1.1 GB», «20 MB», «512 B»; ноль и меньше — «—».
pub fn file_size(bytes: i64) -> String {
    if bytes <= 0 {
        return "—".into();
    }
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < units.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    let text = if unit == 0 {
        format!("{size:.0}")
    } else {
        // "0.#": одна цифра после точки, ноль не пишется
        let rounded = (size * 10.0).round() / 10.0;
        if rounded.fract() == 0.0 {
            format!("{rounded:.0}")
        } else {
            format!("{rounded:.1}")
        }
    };
    format!("{text} {}", units[unit])
}

/// Дата как «March 15, 2024»; пустая — «—».
pub fn date(value: chrono::DateTime<chrono::Utc>) -> String {
    if value == chrono::DateTime::<chrono::Utc>::MIN_UTC || value.timestamp() <= -62_000_000_000 {
        return "—".into();
    }
    value.format("%B %-d, %Y").to_string()
}

/// Дата для русского интерфейса: «15 марта 2024»; пустая — «—».
pub fn date_ru(value: chrono::DateTime<chrono::Utc>) -> String {
    use chrono::Datelike;
    if value == chrono::DateTime::<chrono::Utc>::MIN_UTC || value.timestamp() <= -62_000_000_000 {
        return "—".into();
    }
    const MONTHS: [&str; 12] = ["января", "февраля", "марта", "апреля", "мая", "июня", "июля", "августа", "сентября", "октября", "ноября", "декабря"];
    format!("{} {} {}", value.day(), MONTHS[value.month0() as usize], value.year())
}

/// Описание из поста или админки, написанное в Markdown, — в чистый текст для интерфейса:
/// без звёздочек жирного, подчёркиваний, решёток заголовков и обратных кавычек;
/// пункты списков «- » и «* » становятся «• ». Переносы строк сохраняются.
pub fn plain_text(markdown: &str) -> String {
    markdown
        .lines()
        .map(|line| {
            let trimmed = line.trim_start();
            let indent = &line[..line.len() - trimmed.len()];
            let mut body = trimmed.trim_start_matches('#').trim_start().to_string();
            if trimmed.starts_with('#') && body.is_empty() {
                return String::new();
            }
            if !trimmed.starts_with('#') {
                body = trimmed.to_string();
            }
            for bullet in ["- ", "* ", "+ "] {
                if let Some(rest) = body.strip_prefix(bullet) {
                    body = format!("• {rest}");
                    break;
                }
            }
            let body = body.replace("**", "").replace("__", "").replace('`', "");
            format!("{indent}{body}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    #[test]
    fn markdown_becomes_plain_text() {
        let md =
            "**Adobe After Effects 2020** — программа.\n\n**Основные возможности:**\n- Анимация 2D и 3D.\n* Трекинг.\n## Версия\n`AfterFX.exe` и __важно__";
        assert_eq!(
            super::plain_text(md),
            "Adobe After Effects 2020 — программа.\n\nОсновные возможности:\n• Анимация 2D и 3D.\n• Трекинг.\nВерсия\nAfterFX.exe и важно"
        );
        assert_eq!(super::plain_text("2*3 = 6"), "2*3 = 6", "одиночная звёздочка — не разметка");
    }

    #[test]
    fn sizes_like_csharp() {
        assert_eq!(super::file_size(0), "—");
        assert_eq!(super::file_size(512), "512 B");
        assert_eq!(super::file_size(1536), "1.5 KB");
        assert_eq!(super::file_size(20 * 1024 * 1024), "20 MB");
        assert_eq!(super::file_size(1_197_000_000), "1.1 GB");
    }

    #[test]
    fn dates_in_both_languages() {
        let d = chrono::DateTime::parse_from_rfc3339("2026-11-16T10:00:00Z").unwrap().with_timezone(&chrono::Utc);
        assert_eq!(super::date(d), "November 16, 2026");
        assert_eq!(super::date_ru(d), "16 ноября 2026");
        assert_eq!(super::date_ru(chrono::DateTime::<chrono::Utc>::MIN_UTC), "—");
    }
}
