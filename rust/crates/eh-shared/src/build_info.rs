//! Что за сборка лежит в посте: официальная, RePack, Portable, модифицированная или
//! неизвестного происхождения; автор сборки, версия, архитектура. Источники — текст поста,
//! имена файлов поста и (если уже известны) имена файлов внутри архива.
//!
//! Автор ставится только по явной формулировке («RePack by X», «Репак от X», «Portable by X»).
//! Если источники называют разных авторов, автор не выбирается, а поле уходит на проверку.
//! Тип «Официальная» тоже только со слов поста: подпись проверяется уже на компьютере
//! пользователя перед запуском. Репак не считается безопасным ни при каких условиях.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum BuildKind {
    Official,
    Repack,
    Portable,
    Modified,
    #[default]
    Unknown,
}

impl BuildKind {
    pub fn parse(s: &str) -> Option<BuildKind> {
        Some(match s.trim().to_lowercase().as_str() {
            "official" => BuildKind::Official,
            "repack" => BuildKind::Repack,
            "portable" => BuildKind::Portable,
            "modified" => BuildKind::Modified,
            "unknown" | "" => BuildKind::Unknown,
            _ => return None,
        })
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            BuildKind::Official => "official",
            BuildKind::Repack => "repack",
            BuildKind::Portable => "portable",
            BuildKind::Modified => "modified",
            BuildKind::Unknown => "unknown",
        }
    }

    /// Подпись для людей (русский интерфейс).
    pub fn title(&self) -> &'static str {
        match self {
            BuildKind::Official => "Официальная версия",
            BuildKind::Repack => "RePack",
            BuildKind::Portable => "Portable",
            BuildKind::Modified => "Модифицированная сборка",
            BuildKind::Unknown => "Сборка неизвестного происхождения",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// Файл не запускается и не копируется, установка остальных файлов возможна.
    #[default]
    Warning,
    /// Автоматическая установка запрещена.
    Block,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Finding {
    pub file: String,
    pub severity: Severity,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct BuildInfo {
    pub kind: BuildKind,
    /// Автор сборки — только подтверждённый явной формулировкой.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// x64, x86, arm64 или «x86/x64».
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product: Option<String>,
    /// Версия продукта: год (2024) или номер (5.2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Номер сборки, если рядом с годом есть и он (24.1.0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_number: Option<String>,
    /// Откуда взяты выводы — показывается в админке.
    pub evidence: Vec<String>,
    /// Поля, которые нельзя считать проверенными.
    pub uncertain: Vec<String>,
    pub findings: Vec<Finding>,
}

impl BuildInfo {
    pub fn blocked(&self) -> Option<&Finding> {
        self.findings.iter().find(|f| f.severity == Severity::Block)
    }

    /// «RePack by X», «RePack — автор репака не указан», «Официальная версия», «Portable».
    pub fn label(&self) -> String {
        match (self.kind, &self.author) {
            (BuildKind::Repack, Some(a)) => format!("RePack by {a}"),
            (BuildKind::Repack, None) => "RePack — автор репака не указан".into(),
            (BuildKind::Portable, Some(a)) => format!("Portable by {a}"),
            (BuildKind::Modified, Some(a)) => format!("Модифицированная by {a}"),
            (k, _) => k.title().into(),
        }
    }

    /// Сведения из метаданных установщика как дополнительное доказательство.
    /// SFX-оболочка сборщика с его именем в полях «Компания» и «Копирайт» — это RePack
    /// этого автора. Автор из поста и из файла расходятся — автор не выбирается.
    /// Подписант сертификата только записывается: подпись проверяет клиент перед запуском.
    pub fn apply_installer(&mut self, meta: &crate::pe_meta::InstallerMeta) {
        self.evidence.retain(|e| !(e.contains("метаданные установщика") || e.contains("метаданными установщика") || e.starts_with("Установщик «")));
        let file = &meta.file;
        let holder = meta.copyright_holder();
        if meta.is_repack_shell() {
            if matches!(self.kind, BuildKind::Unknown | BuildKind::Repack) {
                // Других доказательств RePack нет (или это повторное применение) — записываем это
                if !self.evidence.iter().any(|e| e.starts_with("RePack — ")) {
                    self.evidence.push(format!(
                        "RePack — метаданные установщика «{file}»: {}",
                        meta.description.as_deref().or(meta.product.as_deref()).unwrap_or("SFX-модуль")
                    ));
                }
                self.kind = BuildKind::Repack;
            } else {
                self.uncertain.push("kind".into());
                self.evidence.push(format!("Установщик «{file}» — SFX-оболочка сборщика, а пост называет сборку иначе — тип требует проверки"));
            }
            // Автор: имя в «Компании» и «Копирайте». Название самого SFX-инструмента
            // (REPACK.ME, «SFX») автором не считается — тогда автор только по копирайту.
            let tool = |s: &str| {
                let l = s.to_lowercase();
                l.contains("repack") || l.contains("sfx")
            };
            let company = meta.company.as_deref().filter(|c| !tool(c));
            let holder = holder.as_deref().filter(|h| !tool(h));
            let (named, source) = match (company, holder) {
                (Some(c), Some(h)) if c.eq_ignore_ascii_case(h) => (clean_author(c), "компания и копирайт"),
                (Some(c), None) => (clean_author(c), "компания"),
                (None, Some(h)) => (clean_author(h), "копирайт"),
                _ => (None, ""),
            };
            match (named, self.author.clone()) {
                (Some(a), None) if !self.uncertain.iter().any(|u| u == "author") => {
                    self.evidence.push(format!("Автор «{a}» — метаданные установщика «{file}» ({source})"));
                    self.author = Some(a);
                }
                (Some(a), Some(b)) if a.eq_ignore_ascii_case(&b) => {
                    // Автор уже был назван постом — подтверждение; был взят из этих же метаданных — повтор
                    if self.evidence.iter().any(|e| e.starts_with("Автор «")) {
                        self.evidence.push(format!("Автор «{b}» подтверждён метаданными установщика «{file}»"));
                    } else {
                        self.evidence.push(format!("Автор «{a}» — метаданные установщика «{file}» ({source})"));
                    }
                }
                (Some(a), Some(b)) => {
                    self.author = None;
                    if !self.uncertain.iter().any(|u| u == "author") {
                        self.uncertain.push("author".into());
                    }
                    self.evidence.push(format!("Пост называет автора «{b}», а установщик «{file}» — «{a}»: автор не выбран"));
                }
                _ => {}
            }
        } else if let Some(c) = meta.company.as_deref() {
            self.evidence.push(format!("Установщик «{file}»: компания «{c}»{}", meta.version.as_deref().map(|v| format!(", версия {v}")).unwrap_or_default()));
        }
        match &meta.signer {
            Some(s) => self.evidence.push(format!("Установщик «{file}» подписан сертификатом «{s}»; подлинность подписи проверяется на ПК перед запуском")),
            None => self.evidence.push(format!("Установщик «{file}» не подписан цифровой подписью")),
        }
    }
    /// Короткая подпись для выбора версии: «2024 — RePack by X».
    pub fn version_label(&self, version: &str) -> String {
        let v = version.trim();
        let build = match self.kind {
            BuildKind::Unknown => return v.to_string(),
            BuildKind::Official => "Официальная".to_string(),
            _ => self.label(),
        };
        if v.is_empty() {
            build
        } else {
            format!("{v} — {build}")
        }
    }
}

// ------------------------------------------------------------------ шаблоны

static REPACK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(?:re-?pack(?:ed)?|репак)\b").unwrap());
static PORTABLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(?:portable|портабл\w*|портативн\w*)\b|без установки|не требует установки|установка не требуется").unwrap());
static MODIFIED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(?:lite|mod|modded|modified|unlocked|мод|облегч[её]нн\w*|модифицированн\w*)\b").unwrap());
static OFFICIAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(?:официальн\w*|оригинальн\w*|official|original|untouched|без изменений)\b").unwrap());
/// «RePack by X», «Репак от X», «[RePack] by X», «Portable by X», «Repacked by: X».
static AUTHOR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(re-?pack(?:ed)?|репак|portable|портабл\w*|mod(?:ded|ified)?|lite)\b[\]\)]?\s*(?:by|от|автор)\b\s*[:@]?\s*((?:team|group|команд[аы])\s+[\p{L}\p{N}][\p{L}\p{N}_.\-]{0,20}|[\p{L}\p{N}][\p{L}\p{N}_\-]{1,31})",
    )
    .unwrap()
});
static ARCH_64: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(?:x64|x86[_-]64|amd64|win64|64[\s-]?bit|64[\s-]?бит\w*)\b").unwrap());
static ARCH_32: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(?:x86|x32|win32|32[\s-]?bit|32[\s-]?бит\w*)\b").unwrap());
static ARCH_ARM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(?:arm64|aarch64)\b").unwrap());
static YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|[^\d.])((?:19|20)\d{2})(?:$|[^\d.])").unwrap());
static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:^|[^\w.])v?(\d{1,4}(?:\.\d{1,5}){1,3})(?:$|[^\w.])").unwrap());
/// Активаторы, кряки, генераторы ключей: не запускаются никогда.
static LICENSE_TOOL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[^\p{L}])(?:crack(?:ed)?|keygen|key[\s_-]gen|patch(?:er)?|activator|activation[\s_-]+service[\s_-]+unlocker|unlocker|активатор\w*|kms\w*|amtemu|genp|кряк\w*|кейген|таблетк\w*|лекарств\w*)(?:[^\p{L}]|$)").unwrap()
});

/// Активатор, кряк, генератор ключей или файл лицензии для обхода активации: такие файлы
/// не импортируются в каталог и никогда не запускаются.
pub fn is_license_tool(name: &str) -> bool {
    let lower = name.to_lowercase();
    if lower.ends_with(".license") || lower.ends_with(".lic") {
        return true;
    }
    let executable = [".exe", ".msi", ".com", ".dll", ".bat", ".cmd", ".ps1", ".vbs"].iter().any(|e| lower.ends_with(e));
    let path_words = name.split(['/', '\\']).map(readable_file_name).collect::<Vec<_>>().join(" ");
    executable && LICENSE_TOOL.is_match(&path_words)
}

/// Строка описания про активацию или обход лицензии — в описание карточки не попадает.
pub fn is_activation_text(line: &str) -> bool {
    static ACTIVATION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)активац|активир|актив\w*\s+лиценз|лицензи|кряк|crack|keygen|кейген|патч|patch|unlocker|анлокер|таблетк|лекарств|генератор\s+ключ|серийн\w*\s+номер|serial").unwrap()
    });
    ACTIVATION.is_match(line)
}
/// Двойное расширение: «Setup.pdf.exe» выдаёт себя за документ.
static DOUBLE_EXT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\.(?:pdf|docx?|txt|jpe?g|png|gif|mp4|avi|mkv|mp3|zip|rar|7z)\s*\.(?:exe|scr|com|bat|cmd|pif|msi)$").unwrap());

const AUTHOR_STOP: [&str; 24] = [
    "x64",
    "x86",
    "x32",
    "win",
    "win64",
    "win32",
    "windows",
    "multilingual",
    "multi",
    "rus",
    "ru",
    "eng",
    "en",
    "full",
    "final",
    "portable",
    "repack",
    "setup",
    "installer",
    "update",
    "the",
    "and",
    "версия",
    "сборка",
];

/// Расширения, которые нельзя запускать, — признак опасного поста.
const BLOCK_EXT: [&str; 6] = [".scr", ".pif", ".hta", ".lnk", ".cpl", ".jse"];
/// Скрипты: не выполняются, пользователь видит предупреждение.
const SCRIPT_EXT: [&str; 8] = [".bat", ".cmd", ".ps1", ".vbs", ".vbe", ".wsf", ".reg", ".js"];

/// Имя файла как фраза: «Adobe.After.Effects_2024» → «Adobe After Effects 2024».
/// Точки между цифрами остаются (24.1.0).
pub fn readable_file_name(name: &str) -> String {
    let file = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let mut stem = file.to_string();
    // Расширения томов и архивов: .part01.rar, .r00, .7z.001, .exe
    static TAIL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)(?:\.part\d{1,4})?\.(?:rar|zip|7z|exe|msi|r\d{2,3}|\d{3}|jsxbin|jsx|aex|8bf|zxp|ffx)$").unwrap());
    loop {
        let next = TAIL.replace(&stem, "").into_owned();
        if next == stem {
            break;
        }
        stem = next;
    }
    // «x86_64» — это 64 бита: после замены «_» на пробел осталось бы «x86 64»
    static X86_64: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)x86[_\-]64").unwrap());
    let stem = X86_64.replace_all(&stem, "x64").into_owned();
    let chars: Vec<char> = stem.chars().collect();
    let mut out = String::new();
    for (i, c) in chars.iter().enumerate() {
        let between_digits = i > 0 && i + 1 < chars.len() && chars[i - 1].is_ascii_digit() && chars[i + 1].is_ascii_digit();
        if *c == '_' || (*c == '.' && !between_digits) {
            out.push(' ');
        } else {
            out.push(*c);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Первая содержательная строка поста — его заголовок.
pub fn title_line(text: &str) -> Option<String> {
    text.lines()
        // Строка из одних хэштегов («#maxon #redgiant») — не заголовок
        .filter(|l| !l.split_whitespace().all(|w| w.starts_with('#')))
        .map(|l| l.trim_matches(|c: char| !(c.is_alphanumeric() || c == '[' || c == '(' || c == ')' || c == ']') && c != '.').trim())
        .map(|l| l.replace("**", "").replace("__", ""))
        .find(|l| l.chars().filter(|c| c.is_alphabetic()).count() >= 3)
}

fn clean_author(raw: &str) -> Option<String> {
    // «team v.r.» — имя команды из двух слов: точки внутри и в конце — часть имени
    let lower = raw.trim().to_lowercase();
    if let Some(rest) = ["team ", "group ", "команда ", "команды "].iter().find_map(|p| lower.starts_with(p).then(|| raw.trim()[p.len()..].trim())) {
        let rest = rest.trim_start_matches(['-', '_', '.']);
        if rest.chars().any(|c| c.is_alphanumeric()) {
            let word = &raw.trim()[..raw.trim().len() - rest.len()].trim();
            let mut first = word.chars();
            let cap: String = first.next().map(|c| c.to_uppercase().collect::<String>() + first.as_str()).unwrap_or_default();
            return Some(format!("{cap} {rest}"));
        }
    }
    let a = raw.trim_matches(|c: char| c == '-' || c == '_' || c == '.');
    if a.chars().count() < 2 || !a.chars().any(|c| c.is_alphabetic()) || AUTHOR_STOP.contains(&a.to_lowercase().as_str()) {
        return None;
    }
    Some(a.to_string())
}

/// Название продукта из заголовка: всё до версии, слова «RePack», «Portable», скобок и разделителей.
pub fn product_from_title(title: &str) -> Option<String> {
    static CUT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            // Число режет название, только если это не часть слова: «Element 3D», «Cinema 4D»
            r"(?i)(?:\s[\-–—|:]\s|[\[\(|,]|\b(?:re-?pack(?:ed)?|репак|portable|портабл\w*|by|от|x64|x86|win64|win32|multilingual|rus|eng)\b|(?:^|\s)v?\d+(?:\.\d+)*(?:$|[^\p{L}\d.]))",
        )
        .unwrap()
    });
    // «HandBrake-1.11.2», «Tool_v2»: версия, приклеенная дефисом или подчёркиванием к букве
    static GLUED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\p{L}[\-_]v?\d").unwrap());
    // «FlowframesInstaller1410», «Tool Setup»: служебное слово установщика в конце
    static INSTALLER_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[\s\-_]*(?:setup|installer|install|x64|x86)?\d*$").unwrap());
    let mut cut = CUT.find(title).map(|m| m.start()).unwrap_or(title.len());
    if let Some(m) = GLUED.find(title) {
        let first = title[m.start()..].chars().next().map(char::len_utf8).unwrap_or(1);
        cut = cut.min(m.start() + first);
    }
    let mut product = title[..cut].trim().trim_matches(|c: char| !c.is_alphanumeric()).trim().to_string();
    let stripped = INSTALLER_WORD.replace(&product, "").trim().to_string();
    if stripped.chars().filter(|c| c.is_alphabetic()).count() >= 2 {
        product = stripped;
    }
    (product.chars().filter(|c| c.is_alphabetic()).count() >= 2).then_some(product)
}

/// Похоже ли на название программы: не длиннее шести слов и не начинается с предлога.
pub fn plausible_product(p: &str) -> bool {
    let words: Vec<&str> = p.split_whitespace().collect();
    let first = words.first().copied().unwrap_or("");
    let preposition = ["в", "во", "и", "с", "со", "к", "у", "о", "на", "по", "для", "из", "от", "это"].contains(&first);
    !words.is_empty() && words.len() <= 6 && !preposition
}

/// Ключ продукта для группировки версий: строчные слова без знаков.
pub fn product_key(product: &str) -> String {
    product.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(|w| w.to_lowercase()).collect::<Vec<_>>().join(" ")
}

/// Версия (год или номер) и номер сборки из строки: «Adobe Photoshop 2024 v25.1» → (2024, 25.1).
pub fn find_version(text: &str) -> (Option<String>, Option<String>) {
    let year = YEAR.captures(text).map(|c| c[1].to_string());
    let number = NUMBER.captures_iter(text).map(|c| c[1].to_string()).find(|n| !n.contains(' ') && Some(n.as_str()) != year.as_deref());
    match year {
        Some(y) => (Some(y), number),
        None => (number, None),
    }
}

/// Проверка одного файла поста или архива на опасные признаки.
pub fn inspect_file(name: &str) -> Option<Finding> {
    let file = name.rsplit(['/', '\\']).next().unwrap_or(name).trim();
    let lower = file.to_lowercase();
    if DOUBLE_EXT.is_match(file) {
        return Some(Finding {
            file: file.into(), severity: Severity::Block, reason: "Двойное расширение: исполняемый файл выдаёт себя за документ.".into()
        });
    }
    if BLOCK_EXT.iter().any(|e| lower.ends_with(e)) {
        return Some(Finding {
            file: file.into(),
            severity: Severity::Block,
            reason: "Тип файла, который в установочных пакетах не встречается и часто используется вредоносами.".into(),
        });
    }
    // Двоичные модули плагинов — тоже код: «Crack\Element.aex» — пропатченный плагин
    let executable = [".exe", ".msi", ".com", ".dll", ".aex", ".8bf", ".plugin"].iter().any(|e| lower.ends_with(e)) || SCRIPT_EXT.iter().any(|e| lower.ends_with(e));
    // Папка тоже выдаёт: Crack\amtlib.dll, «Лекарство»\patch.exe
    let path_words = name.split(['/', '\\']).map(readable_file_name).collect::<Vec<_>>().join(" ");
    if executable && LICENSE_TOOL.is_match(&path_words) {
        return Some(Finding {
            file: file.into(),
            severity: Severity::Warning,
            reason: "Похоже на активатор, кряк или генератор ключей — Editor Helper такие файлы не запускает.".into(),
        });
    }
    if SCRIPT_EXT.iter().any(|e| lower.ends_with(e)) {
        return Some(Finding {
            file: file.into(), severity: Severity::Warning, reason: "Скрипт в пакете не выполняется автоматически.".into()
        });
    }
    None
}

/// Нельзя запускать: активаторы, скрипты, опасные типы.
pub fn is_forbidden_executable(name: &str) -> bool {
    inspect_file(name).is_some()
}

/// Разбор сборки. `inner` — имена файлов внутри архивов, если они уже известны.
pub fn analyze(post_text: &str, file_names: &[&str], inner: &[&str]) -> BuildInfo {
    let mut info = BuildInfo::default();
    let title = title_line(post_text);
    let readable: Vec<String> = file_names.iter().map(|n| readable_file_name(n)).collect();
    let mut sources: Vec<(String, String)> = vec![];
    if let Some(t) = &title {
        sources.push(("заголовок поста".into(), t.clone()));
    }
    if !post_text.trim().is_empty() {
        sources.push(("текст поста".into(), post_text.to_string()));
    }
    for (raw, r) in file_names.iter().zip(&readable) {
        sources.push((format!("файл «{raw}»"), r.clone()));
    }
    for name in inner {
        sources.push((format!("файл в архиве «{name}»"), readable_file_name(name)));
    }

    // ---------- автор: только явная формулировка, разные авторы — не выбираем
    let mut authors: Vec<(String, String, String)> = vec![]; // (автор, тип-слово, источник)
    for (src, text) in &sources {
        for c in AUTHOR.captures_iter(text) {
            if let Some(a) = clean_author(&c[2]) {
                if !authors.iter().any(|(x, _, _)| x.eq_ignore_ascii_case(&a)) {
                    authors.push((a, c[1].to_lowercase(), src.clone()));
                }
            }
        }
    }
    match authors.len() {
        0 => {}
        1 => {
            let (a, word, src) = &authors[0];
            info.author = Some(a.clone());
            info.evidence.push(format!("Автор «{a}» — {src} («{word} by {a}»)"));
        }
        _ => {
            let list: Vec<String> = authors.iter().map(|(a, _, s)| format!("«{a}» ({s})")).collect();
            info.uncertain.push("author".into());
            info.evidence.push(format!("Разные авторы сборки: {} — автор не выбран", list.join(", ")));
        }
    }

    // ---------- тип сборки
    let found = |re: &Regex| sources.iter().find(|(_, t)| re.is_match(t)).map(|(s, _)| s.clone());
    let repack = found(&REPACK);
    let portable = found(&PORTABLE);
    let modified = found(&MODIFIED);
    let official = found(&OFFICIAL);
    let author_word = authors.first().map(|(_, w, _)| w.clone()).unwrap_or_default();
    info.kind = if let Some(src) = &repack {
        info.evidence.push(format!("RePack — {src}"));
        if let Some(p) = &portable {
            info.evidence.push(format!("Упомянут и Portable — {p}: установщик может предлагать оба режима"));
        }
        BuildKind::Repack
    } else if let Some(src) = &portable {
        info.evidence.push(format!("Portable — {src}"));
        BuildKind::Portable
    } else if let Some(src) = &modified {
        info.evidence.push(format!("Модифицированная сборка — {src}"));
        BuildKind::Modified
    } else if let Some(src) = &official {
        info.evidence.push(format!("Официальная — со слов поста ({src}); подпись проверится перед запуском"));
        BuildKind::Official
    } else {
        BuildKind::Unknown
    };
    // Автор, названный при «Portable by», но тип вышел другим — автор всё равно автор сборки
    if info.author.is_some() && info.kind == BuildKind::Unknown {
        info.kind = if author_word.starts_with("port") || author_word.starts_with("портаб") { BuildKind::Portable } else { BuildKind::Repack };
    }
    if (official.is_some() && (repack.is_some() || modified.is_some())) && !info.uncertain.contains(&"kind".to_string()) {
        info.uncertain.push("kind".into());
        info.evidence.push("Пост называет сборку и официальной, и изменённой — тип требует проверки".into());
    }

    // ---------- архитектура
    let all_text: String = sources.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join("\n");
    let (a64, a32, arm) = (ARCH_64.is_match(&all_text), ARCH_32.is_match(&all_text), ARCH_ARM.is_match(&all_text));
    info.arch = match (a64, a32, arm) {
        (_, _, true) => Some("arm64".into()),
        (true, true, _) => Some("x86/x64".into()),
        (true, false, _) => Some("x64".into()),
        (false, true, _) => Some("x86".into()),
        _ => None,
    };

    // ---------- продукт и версия: заголовок главнее имён файлов
    let first_file = readable.iter().find(|r| r.chars().any(|c| c.is_alphabetic())).cloned();
    // Первая строка поста бывает инструкцией («устанавливаем максон апп и закрываем его…»)
    // или фразой («в redgiant-2026.3.0-win.exe хранятся…»): тогда название — по имени файла
    let title = title.filter(|t| product_from_title(t).is_some_and(|p| plausible_product(&p)));
    let base = title.clone().or(first_file.clone()).unwrap_or_default();
    info.product = product_from_title(&base).filter(|p| plausible_product(p)).or_else(|| first_file.as_deref().and_then(product_from_title));
    let (version, build) = find_version(&base);
    let (version, build) = if version.is_none() { first_file.as_deref().map(find_version).unwrap_or((None, None)) } else { (version, build) };
    info.version = version;
    info.build_number = build;
    if info.product.is_none() {
        info.uncertain.push("product".into());
    }
    if info.version.is_none() {
        info.uncertain.push("version".into());
    }

    // ---------- опасные файлы
    for name in file_names.iter().chain(inner.iter()) {
        if let Some(f) = inspect_file(name) {
            info.findings.push(f);
        }
    }
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repack_author_from_title_and_files() {
        let b = analyze("Adobe After Effects 2024 v24.1.0 — RePack by KpoJIuK\nОписание…", &["AE_2024_x64.part1.rar", "AE_2024_x64.part2.rar"], &[]);
        assert_eq!(b.kind, BuildKind::Repack);
        assert_eq!(b.author.as_deref(), Some("KpoJIuK"));
        assert_eq!(b.product.as_deref(), Some("Adobe After Effects"));
        assert_eq!(b.version.as_deref(), Some("2024"));
        assert_eq!(b.build_number.as_deref(), Some("24.1.0"));
        assert_eq!(b.arch.as_deref(), Some("x64"));
        assert_eq!(b.version_label("2024"), "2024 — RePack by KpoJIuK");

        let b = analyze("", &["Adobe.Photoshop.2022.v23.5.RePack.by.m0nkrus.exe"], &[]);
        assert_eq!((b.kind, b.author.as_deref(), b.version.as_deref()), (BuildKind::Repack, Some("m0nkrus"), Some("2022")));
        assert_eq!(b.product.as_deref(), Some("Adobe Photoshop"));
        let b = analyze("Photoshop 2021 Репак от Diakov", &[], &[]);
        assert_eq!(b.author.as_deref(), Some("Diakov"));
    }

    #[test]
    fn author_is_never_invented() {
        // RePack без автора
        let b = analyze("Adobe Premiere Pro 2023 RePack", &["Premiere.rar"], &[]);
        assert_eq!(b.kind, BuildKind::Repack);
        assert_eq!(b.author, None);
        assert_eq!(b.label(), "RePack — автор репака не указан");
        // «by» без слова RePack — не автор сборки (это может быть автор плагина или канала)
        let b = analyze("Motion Tools Pro 2.1 by Mt. Mograph", &[], &[]);
        assert_eq!((b.kind, b.author.as_deref()), (BuildKind::Unknown, None));
        // Мусорные слова после by
        let b = analyze("Tool RePack by x64", &[], &[]);
        assert_eq!(b.author, None);
        let b = analyze("Репак отличный, ставится тихо", &[], &[]);
        assert_eq!((b.kind, b.author.as_deref()), (BuildKind::Repack, None), "«от» внутри слова — не автор");
        // Два разных автора: не выбираем
        let b = analyze("After Effects 2022 RePack by Alpha", &["AE2022_RePack_by_Beta.exe"], &[]);
        assert_eq!(b.author, None);
        assert!(b.uncertain.contains(&"author".to_string()), "{b:?}");
    }

    #[test]
    fn installer_metadata() {
        use crate::pe_meta::InstallerMeta;
        let shell = |company: &str| InstallerMeta {
            file: "Setup.exe".into(),
            company: Some(company.into()),
            copyright: Some(format!("© {company}")),
            description: Some("SFX module".into()),
            ..Default::default()
        };
        // Пост молчит об авторе — автор из метаданных
        let mut b = analyze("Adobe After Effects 2024", &["AE_2024.exe"], &[]);
        b.apply_installer(&shell("KpoJIuK"));
        assert_eq!(b.label(), "RePack by KpoJIuK");
        // Повторно — те же доказательства, без дублей
        let n = b.evidence.len();
        b.apply_installer(&shell("KpoJIuK"));
        assert_eq!(b.evidence.len(), n);
        // «Компания» — название SFX-инструмента, автор только в копирайте
        let mut b = analyze("Adobe After Effects 2020", &[], &[]);
        b.apply_installer(&InstallerMeta {
            file: "AE2020.exe".into(),
            company: Some("REPACK.ME".into()),
            copyright: Some("© KpoJIuK".into()),
            description: Some("REPACK.ME SFX module".into()),
            ..Default::default()
        });
        assert_eq!(b.label(), "RePack by KpoJIuK");
        // Совпадает — подтверждение
        let mut b = analyze("Adobe After Effects 2024 RePack by KpoJIuK", &[], &[]);
        b.apply_installer(&shell("KpoJIuK"));
        assert!(b.evidence.iter().any(|e| e.contains("подтверждён")));
        // Расходится — автор не выбирается
        let mut b = analyze("Adobe After Effects 2024 RePack by m0nkrus", &[], &[]);
        b.apply_installer(&shell("KpoJIuK"));
        assert_eq!((b.author.as_deref(), b.label().as_str()), (None, "RePack — автор репака не указан"));
        assert!(b.uncertain.contains(&"author".to_string()));
        // Обычный установщик производителя: тип не меняется
        let mut b = analyze("Topaz Video Enhance AI 2.6.4", &[], &[]);
        b.apply_installer(&InstallerMeta { file: "veai.exe".into(), company: Some("Topaz Labs LLC".into()), ..Default::default() });
        assert_eq!(b.kind, BuildKind::Unknown);
        assert!(b.evidence.iter().any(|e| e.contains("не подписан")));
    }
    #[test]
    fn kinds() {
        assert_eq!(analyze("Adobe Media Encoder 2024 официальный установщик", &[], &[]).kind, BuildKind::Official);
        let p = analyze("", &["Everything_1.4.1_Portable.zip"], &[]);
        assert_eq!(p.kind, BuildKind::Portable);
        assert_eq!(p.version.as_deref(), Some("1.4.1"));
        assert_eq!(p.product.as_deref(), Some("Everything"));
        assert_eq!(analyze("HandBrake 1.7 — не требует установки", &[], &[]).kind, BuildKind::Portable);
        assert_eq!(analyze("Audition 2023 Lite", &[], &[]).kind, BuildKind::Modified);
        assert_eq!(analyze("Some Program 3.0", &["setup.exe"], &[]).kind, BuildKind::Unknown);
        assert_eq!(analyze("X 1.0 Portable by Alex", &[], &[]).author.as_deref(), Some("Alex"));
        let both = analyze("Photoshop 2024 RePack & Portable by Dodakaedr", &[], &[]);
        assert_eq!((both.kind, both.author.as_deref()), (BuildKind::Repack, Some("Dodakaedr")));
        let contradict = analyze("Официальная сборка, RePack by Z", &[], &[]);
        assert!(contradict.uncertain.contains(&"kind".to_string()));
    }

    #[test]
    fn arch_and_versions() {
        assert_eq!(analyze("App 2.0 x86/x64", &[], &[]).arch.as_deref(), Some("x86/x64"));
        assert_eq!(analyze("App 2.0 (32-bit)", &[], &[]).arch.as_deref(), Some("x86"));
        assert_eq!(analyze("App", &[], &[]).version, None);
        assert!(analyze("App", &[], &[]).uncertain.contains(&"version".into()));
        assert_eq!(analyze("Item 120245 build", &[], &[]).version, None, "год внутри числа");
    }

    #[test]
    fn dangerous_files() {
        let b = analyze("AE 2024", &["AE.part1.rar"], &["Crack/amtemu.v0.9.2.exe", "Setup/Set-up.exe", "readme.pdf.exe", "fix.bat"]);
        let files: Vec<(&str, Severity)> = b.findings.iter().map(|f| (f.file.as_str(), f.severity)).collect();
        assert_eq!(files, vec![("amtemu.v0.9.2.exe", Severity::Warning), ("readme.pdf.exe", Severity::Block), ("fix.bat", Severity::Warning)]);
        assert!(b.blocked().is_some());
        assert!(is_forbidden_executable("Keygen.exe") && is_forbidden_executable("Photoshop_Patcher.exe") && is_forbidden_executable("KMSAuto.exe"));
        assert!(!is_forbidden_executable("Set-up.exe") && !is_forbidden_executable("Install.msi") && !is_forbidden_executable("Patch Notes.txt"));
        assert!(!is_forbidden_executable("Dispatcher.exe"), "слово внутри другого слова не считается");
    }

    #[test]
    fn team_authors_and_license_tools() {
        // «репак от team v.r.» — команда из двух слов, а не «team»
        let b = analyze("#borisfx #sapphire #plugin #ae\nрепак от team v.r.", &["Boris FX Sapphire AE 2025 CE.exe"], &[]);
        assert_eq!((b.kind, b.author.as_deref()), (BuildKind::Repack, Some("Team v.r.")), "{b:?}");
        // Автор активатора — не автор репака
        let b = analyze("- применяем activation service unlocker от team v.r.", &["RedGiant-2026.0.0-Win.exe"], &[]);
        assert_eq!(b.author, None);
        assert!(is_license_tool("RedGiant Activation Service Unlocker 2026.0.0.exe"));
        assert!(is_license_tool("ElementLicense.license") && is_license_tool("x.lic"));
        assert!(!is_license_tool("RedGiant-2026.1.0-Win.exe") && !is_license_tool("Unlocker Guide.txt"));
        assert!(is_activation_text("В открывшемся окне укажите данный файл в качестве лицензии"));
        assert!(is_activation_text("- применяем activation service unlocker"));
        assert!(!is_activation_text("Unmult — это плагин, который удаляет чёрный фон"));
    }

    #[test]
    fn helpers() {
        assert_eq!(readable_file_name("Adobe.After.Effects_2024_v24.1.0.part01.rar"), "Adobe After Effects 2024 v24.1.0");
        assert_eq!(title_line("\n🔥 **Adobe Audition 2024** 🔥\nтекст").as_deref(), Some("Adobe Audition 2024"));
        assert_eq!(product_key("Adobe After-Effects"), "adobe after effects");
        assert_eq!(product_from_title("Red Giant Universe 2024.2 (x64)").as_deref(), Some("Red Giant Universe"));
        assert_eq!(product_from_title("DUIK Ángela — rigging for AE").as_deref(), Some("DUIK Ángela"));
        // Имена настоящих постов канала
        assert_eq!(product_from_title("HandBrake-1.11.2").as_deref(), Some("HandBrake"));
        assert_eq!(product_from_title("HandBrake-1.11.2-x86_64-Win_GUI").as_deref(), Some("HandBrake"));
        assert_eq!(product_from_title("FlowframesInstaller1410").as_deref(), Some("Flowframes"));
        assert_eq!(product_from_title("Topaz Photo AI v1.5.3").as_deref(), Some("Topaz Photo AI"));
        assert_eq!(product_from_title("Adobe After Effects 2026").as_deref(), Some("Adobe After Effects"));
        assert_eq!(product_from_title("Red Giant Setup").as_deref(), Some("Red Giant"));
        // Инструкция или фраза вместо заголовка — название по имени файла (посты 69 и 70 канала)
        let b = analyze("- устанавливаем максон апп и закрываем его после установки, он нам не нужен", &["Maxon_App_2026.0.0_Win.exe"], &[]);
        assert_eq!((b.product.as_deref(), b.version.as_deref()), (Some("Maxon App"), Some("2026.0.0")));
        let b = analyze("#maxon #redgiant\n\nв redgiant-2026.3.0-win.exe хранятся и распаковываются следующие пакеты", &["RedGiant-2026.3.0-Win.exe"], &[]);
        assert_eq!(b.product.as_deref(), Some("RedGiant"));
        assert!(plausible_product("Adobe After Effects") && !plausible_product("в redgiant"));
        // Цифра внутри названия — не версия
        assert_eq!(product_from_title("Element 3D — 3D-плагин для After Effects").as_deref(), Some("Element 3D"));
        assert_eq!(product_from_title("Element 3D 2.2.3").as_deref(), Some("Element 3D"));
        assert_eq!(product_from_title("Cinema 4D 2024").as_deref(), Some("Cinema 4D"));
        assert_eq!(product_from_title("Deep Glow 2").as_deref(), Some("Deep Glow"));
        assert_eq!(product_from_title("Boris FX Sapphire AE 2025 CE").as_deref(), Some("Boris FX Sapphire AE"));
        let b = analyze("", &["HandBrake-1.11.2-x86_64-Win_GUI.exe"], &[]);
        assert_eq!((b.product.as_deref(), b.version.as_deref(), b.arch.as_deref()), (Some("HandBrake"), Some("1.11.2"), Some("x64")));
    }
}
