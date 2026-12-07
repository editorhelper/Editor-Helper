//! Версии одной программы (перенос CardVersions.cs): токен версии в названии,
//! название для другой версии, подписи версий карточки, порядок версий.
//! Регулярные выражения C# с просмотром назад заменены ручным разбором с теми же
//! границами слова: Rust-regex не поддерживает lookbehind.

use crate::model::{Resource, ResourcePackage, ResourceType};

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// Годы 19xx/20xx, не являющиеся частью другого числа: (начало, конец) в символах.
fn years(chars: &[char]) -> Vec<(usize, usize)> {
    let mut out = vec![];
    let mut i = 0;
    while i + 4 <= chars.len() {
        let w = &chars[i..i + 4];
        let digits = w.iter().all(|c| c.is_ascii_digit());
        let century = (w[0] == '1' && w[1] == '9') || (w[0] == '2' && w[1] == '0');
        let before_ok = i == 0 || !(chars[i - 1].is_ascii_digit() || chars[i - 1] == '.');
        let after_ok = i + 4 == chars.len() || !(chars[i + 4].is_ascii_digit() || chars[i + 4] == '.');
        if digits && century && before_ok && after_ok {
            out.push((i, i + 4));
            i += 4;
        } else {
            i += 1;
        }
    }
    out
}

/// Номера вида 17.0, v2.1.4 — отдельными словами.
fn numbers(chars: &[char]) -> Vec<(usize, usize)> {
    let mut out = vec![];
    let mut i = 0;
    while i < chars.len() {
        if let Some(end) = number_at(chars, i) {
            out.push((i, end));
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

fn number_at(chars: &[char], i: usize) -> Option<usize> {
    if i > 0 && (is_word(chars[i - 1]) || chars[i - 1] == '.') {
        return None;
    }
    let mut p = i;
    if p < chars.len() && (chars[p] == 'v' || chars[p] == 'V') && chars.get(p + 1).is_some_and(|c| c.is_ascii_digit()) {
        p += 1;
    }
    let digits_start = p;
    while p < chars.len() && chars[p].is_ascii_digit() {
        p += 1;
    }
    if p == digits_start {
        return None;
    }
    // Концы групп «.digits»: проверяем от самой длинной к короткой, как жадный regex с откатом
    let mut ends = vec![];
    let mut q = p;
    while q < chars.len() && chars[q] == '.' && chars.get(q + 1).is_some_and(|c| c.is_ascii_digit()) {
        q += 1;
        while q < chars.len() && chars[q].is_ascii_digit() {
            q += 1;
        }
        ends.push(q);
    }
    ends.into_iter().rev().find(|&e| e == chars.len() || !(is_word(chars[e]) || chars[e] == '.'))
}

fn last_match(chars: &[char], found: Vec<(usize, usize)>) -> Option<String> {
    found.last().map(|(a, b)| chars[*a..*b].iter().collect())
}

/// Позиция токена целым словом (без учёта регистра), начиная с `from` (в символах).
fn index_of_token(text: &[char], token: &[char], from: usize) -> Option<usize> {
    if token.is_empty() || token.len() > text.len() {
        return None;
    }
    let mut i = from;
    while i + token.len() <= text.len() {
        if text[i..i + token.len()].iter().zip(token).all(|(a, b)| lower(*a) == lower(*b)) {
            let end = i + token.len();
            let before = i > 0 && (is_word(text[i - 1]) || text[i - 1] == '.');
            let after = end < text.len() && (is_word(text[end]) || (text[end] == '.' && end + 1 < text.len() && text[end + 1].is_ascii_digit()));
            if !before && !after {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// Ссылка на сообщение Telegram (пост с файлом в хранилище): `t.me/c/<канал>/<номер>` или
/// `t.me/<канал>/<номер>`. Ссылка на сам канал или чат разработчика такой не считается.
pub fn is_storage_link(url: &str) -> bool {
    let rest = url.trim().split_once("://").map(|(_, r)| r).unwrap_or(url.trim());
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if !matches!(host, "t.me" | "telegram.me" | "telegram.dog") {
        return false;
    }
    let path = path.split(['?', '#']).next().unwrap_or("");
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let number = |p: &&str| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit());
    match parts.as_slice() {
        ["c", channel, message, ..] => number(channel) && number(message),
        [_, message] | [_, _, message] => number(message),
        _ => false,
    }
}

/// Есть ли в тексте фраза целиком (не кусок другого слова или числа).
pub fn contains_whole(text: &str, phrase: &str) -> bool {
    let t: Vec<char> = text.chars().collect();
    let p: Vec<char> = phrase.trim().chars().collect();
    index_of_token(&t, &p, 0).is_some()
}

/// Часть названия, обозначающая версию: версия карточки (если есть в названии), иначе
/// последний год или номер вида 17.0. None — версии в названии нет.
pub fn version_token(title: &str, version: Option<&str>) -> Option<String> {
    if title.trim().is_empty() {
        return None;
    }
    let chars: Vec<char> = title.chars().collect();
    if let Some(v) = version.map(str::trim).filter(|v| !v.is_empty()) {
        let vc: Vec<char> = v.chars().collect();
        if index_of_token(&chars, &vc, 0).is_some() {
            return Some(v.to_string());
        }
    }
    last_match(&chars, years(&chars)).or_else(|| last_match(&chars, numbers(&chars)))
}

fn replace_token(text: &str, token: &str, replacement: &str) -> String {
    let t: Vec<char> = text.chars().collect();
    let k: Vec<char> = token.chars().collect();
    let mut out = String::new();
    let mut pos = 0;
    while let Some(at) = index_of_token(&t, &k, pos) {
        out.extend(&t[pos..at]);
        out.push_str(replacement);
        pos = at + k.len();
        if pos >= t.len() {
            break;
        }
    }
    out.extend(&t[pos.min(t.len())..]);
    out
}

/// Название для другой версии: токен заменён, а если его нет — версия дописана.
pub fn title_for(title: &str, token: Option<&str>, new_version: &str) -> String {
    let v = new_version.trim();
    if v.is_empty() {
        return title.to_string();
    }
    if let Some(t) = token.filter(|t| contains_whole(title, t)) {
        return replace_token(title, t, v);
    }
    format!("{} {v}", title.trim_end())
}

/// Признак установки для другой версии: токен заменяется; нет токена — признак общий
/// для всех версий, он отметил бы чужую версию и поэтому сбрасывается.
pub fn detection_for(value: Option<&str>, token: Option<&str>, new_version: &str) -> Option<String> {
    let value = value.filter(|v| !v.trim().is_empty())?;
    let token = token.filter(|t| contains_whole(value, t))?;
    Some(if new_version.trim().is_empty() { value.to_string() } else { replace_token(value, token, new_version.trim()) })
}

/// Название без версии: по нему версии одной программы узнают друг друга.
pub fn base_title(title: &str) -> String {
    let chars: Vec<char> = title.chars().collect();
    let mut without_years = String::new();
    let mut pos = 0;
    for (a, b) in years(&chars) {
        without_years.extend(&chars[pos..a]);
        without_years.push(' ');
        pos = b;
    }
    without_years.extend(&chars[pos..]);
    let chars: Vec<char> = without_years.chars().collect();
    let mut without_numbers = String::new();
    let mut pos = 0;
    for (a, b) in numbers(&chars) {
        without_numbers.extend(&chars[pos..a]);
        without_numbers.push(' ');
        pos = b;
    }
    without_numbers.extend(&chars[pos..]);
    let mut out = String::new();
    let mut gap = false;
    for c in without_numbers.chars() {
        if c.is_whitespace() || matches!(c, '-' | '–' | '—' | ':' | '(' | ')') {
            gap = true;
        } else {
            if gap && !out.is_empty() {
                out.push(' ');
            }
            gap = false;
            out.extend(c.to_lowercase());
        }
    }
    out
}

/// Ключ сортировки версий как System.Version (пропущенные части — -1).
pub fn sort_key(label: &str) -> [i64; 4] {
    let chars: Vec<char> = label.chars().collect();
    let start = chars.iter().position(|c| c.is_ascii_digit());
    let Some(start) = start else { return [0, 0, -1, -1] };
    let mut parts: Vec<String> = vec![String::new()];
    let mut p = start;
    while p < chars.len() {
        let c = chars[p];
        if c.is_ascii_digit() {
            parts.last_mut().unwrap().push(c);
        } else if c == '.' && parts.len() < 4 && chars.get(p + 1).is_some_and(|n| n.is_ascii_digit()) {
            parts.push(String::new());
        } else {
            break;
        }
        p += 1;
    }
    if parts.len() == 1 {
        parts.push("0".into());
    }
    let mut key = [-1i64; 4];
    for (i, part) in parts.iter().enumerate().take(4) {
        match part.parse::<i32>() {
            Ok(v) => key[i] = v as i64,
            Err(_) => return [0, 0, -1, -1],
        }
    }
    key
}

/// Способ установки версии: «EXE» или «RAR».
pub fn method_label(package: &ResourcePackage) -> &'static str {
    match package.mode.to_lowercase().as_str() {
        "exe" => "EXE",
        "rar" => "RAR",
        _ => {
            let names: Vec<&str> = package.files.iter().map(|f| f.name.as_str()).collect();
            let plan = eh_shared::package_plan::plan(&names, &package.mode, package.installer_path.as_deref());
            if plan.scenario == eh_shared::PackageScenario::SingleInstaller {
                "EXE"
            } else {
                "RAR"
            }
        }
    }
}

/// Подписи версий карточки: «2024», «2020». Сборка видна, если её тип известен:
/// «2024 — RePack by X», «2024 — Официальная». Разные сборки одной версии не сливаются:
/// при совпадении добавляется способ («2020 · EXE»), а если и он совпал — номер.
pub fn package_labels(card: &Resource) -> Vec<String> {
    let packages = card.install_packages();
    let versions: Vec<String> = packages
        .iter()
        .map(|p| match p.version.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            Some(v) => v.to_string(),
            None => version_label(card),
        })
        .collect();
    let base: Vec<String> = packages.iter().zip(&versions).map(|(p, v)| p.build_label(v)).collect();
    let count = |list: &[String], s: &str| list.iter().filter(|v| v.to_lowercase() == s.to_lowercase()).count();
    let with_method: Vec<String> = packages
        .iter()
        .enumerate()
        .map(|(i, p)| if count(&base, &base[i]) > 1 { format!("{} · {}", base[i], method_label(p)) } else { base[i].clone() })
        .collect();
    let mut seen: Vec<String> = vec![];
    with_method
        .iter()
        .map(|l| {
            let n = count(&seen, l) + 1;
            seen.push(l.clone());
            if count(&with_method, l) > 1 {
                format!("{l} №{n}")
            } else {
                l.clone()
            }
        })
        .collect()
}

/// Подпись, когда ни пост, ни файлы версии не назвали.
fn no_version() -> String {
    crate::lang::t("версия не указана", "version not specified").to_string()
}

pub fn version_label(r: &Resource) -> String {
    match version_token(&r.title, Some(&r.version)) {
        Some(v) => v,
        None if r.version.trim().is_empty() => no_version(),
        None => r.version.clone(),
    }
}

/// Версия на карточке: «v2.2.3», а без известной версии — «версия не указана».
pub fn version_caption(r: &Resource) -> String {
    if r.version.trim().is_empty() {
        no_version()
    } else {
        format!("v{}", r.version.trim())
    }
}

/// Другие версии той же программы в каталоге, от новой к старой.
pub fn other_versions<'a>(resource: &Resource, catalog: &'a [Resource]) -> Vec<&'a Resource> {
    let key = base_title(&resource.title);
    if key.is_empty() || version_token(&resource.title, Some(&resource.version)).is_none() {
        return vec![];
    }
    let mut list: Vec<&Resource> = catalog
        .iter()
        .filter(|r| {
            r.id != resource.id
                && r.resource_type() == resource.resource_type()
                && r.application.eq_ignore_ascii_case(&resource.application)
                && version_token(&r.title, Some(&r.version)).is_some()
                && base_title(&r.title) == key
        })
        .collect();
    list.sort_by(|a, b| sort_key(&version_label(b)).cmp(&sort_key(&version_label(a))));
    list
}

/// Тип нужен в группировке поиска; здесь для удобства.
pub fn type_name(t: ResourceType) -> &'static str {
    t.as_str()
}

/// Программа-редактор, к которой относится карточка. У отдельной программы (HandBrake,
/// Topaz) поле «Программа» на сервере обязательное и заполнено редактором по умолчанию —
/// его не показываем, чтобы карточка не выглядела плагином для After Effects.
pub fn shown_application(r: &crate::model::Resource) -> String {
    let app = r.application.trim();
    if r.resource_type() == ResourceType::Program && !r.title.to_lowercase().contains(&app.to_lowercase()) {
        return String::new();
    }
    app.to_string()
}
