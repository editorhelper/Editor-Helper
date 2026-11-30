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
