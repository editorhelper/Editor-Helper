//! Декларативная конфигурация установки одной версии (одной сборки) и её автоматическое
//! составление по посту. Все программы ставит один движок клиента; отличия между
//! программами — только в этих данных: способ (установщик, portable, копирование файлов
//! плагина или скрипта, ручная установка), путь к установщику, главный EXE portable-версии,
//! целевая папка редактора и способ проверить, что установка удалась.
//!
//! Что не подтверждено данными поста, попадает в `review` («Требует проверки»), а не
//! выдаётся за проверенную настройку.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::build_info::{self, BuildInfo, BuildKind};
use crate::lang::t;
use crate::package_plan::{plan, PackagePlan, PackageScenario};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum InstallMethod {
    /// Запуск установщика .exe/.msi (из поста или из архива).
    #[default]
    Installer,
    /// Распаковка (или копирование одного EXE) в папку, выбранную пользователем.
    Portable,
    /// Копирование файлов плагина или скрипта в папку редактора.
    Copy,
    /// Автоматически ставить нельзя: файлы скачиваются, дальше — по инструкции.
    Manual,
}

impl InstallMethod {
    pub fn parse(s: &str) -> Option<InstallMethod> {
        Some(match s.trim().to_lowercase().as_str() {
            "installer" | "" => InstallMethod::Installer,
            "portable" => InstallMethod::Portable,
            "copy" => InstallMethod::Copy,
            "manual" => InstallMethod::Manual,
            _ => return None,
        })
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            InstallMethod::Installer => "installer",
            InstallMethod::Portable => "portable",
            InstallMethod::Copy => "copy",
            InstallMethod::Manual => "manual",
        }
    }
    pub fn title(&self) -> &'static str {
        match self {
            InstallMethod::Installer => t("Установщик", "Installer"),
            InstallMethod::Portable => t("Portable: распаковка в папку", "Portable: unpack to a folder"),
            InstallMethod::Copy => t("Копирование в папку редактора", "Copy to the editor folder"),
            InstallMethod::Manual => t("Ручная установка", "Manual installation"),
        }
    }
}

/// Стандартные папки редакторов. Путь строится от найденной установки редактора, а
/// пользовательские папки — от профиля; другие места движок не трогает.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TargetKind {
    /// After Effects: Support Files\Scripts (меню «Файл → Сценарии»).
    AeScripts,
    /// After Effects: Support Files\Scripts\ScriptUI Panels (меню «Окно»).
    AeScriptUiPanels,
    /// After Effects: Support Files\Plug-ins.
    AePlugins,
    /// After Effects: Документы\Adobe\After Effects <версия>\User Presets.
    AePresets,
    /// Photoshop: Presets\Scripts.
    PsScripts,
    /// Photoshop: Plug-ins.
    PsPlugins,
    /// Расширение CEP: %APPDATA%\Adobe\CEP\extensions.
    CepExtension,
}

impl TargetKind {
    pub fn parse(s: &str) -> Option<TargetKind> {
        Some(match s.trim().to_lowercase().as_str() {
            "aescripts" => TargetKind::AeScripts,
            "aescriptuipanels" => TargetKind::AeScriptUiPanels,
            "aeplugins" => TargetKind::AePlugins,
            "aepresets" => TargetKind::AePresets,
            "psscripts" => TargetKind::PsScripts,
            "psplugins" => TargetKind::PsPlugins,
            "cepextension" => TargetKind::CepExtension,
            _ => return None,
        })
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            TargetKind::AeScripts => "aeScripts",
            TargetKind::AeScriptUiPanels => "aeScriptUiPanels",
            TargetKind::AePlugins => "aePlugins",
            TargetKind::AePresets => "aePresets",
            TargetKind::PsScripts => "psScripts",
            TargetKind::PsPlugins => "psPlugins",
            TargetKind::CepExtension => "cepExtension",
        }
    }
    pub fn app(&self) -> &'static str {
        match self {
            TargetKind::AeScripts | TargetKind::AeScriptUiPanels | TargetKind::AePlugins | TargetKind::AePresets => "After Effects",
            TargetKind::PsScripts | TargetKind::PsPlugins => "Photoshop",
            TargetKind::CepExtension => "Adobe CEP",
        }
    }
    pub fn title(&self) -> &'static str {
        match self {
            TargetKind::AeScripts => "After Effects → Scripts",
            TargetKind::AeScriptUiPanels => "After Effects → ScriptUI Panels",
            TargetKind::AePlugins => "After Effects → Plug-ins",
            TargetKind::AePresets => "After Effects → User Presets",
            TargetKind::PsScripts => "Photoshop → Presets\\Scripts",
            TargetKind::PsPlugins => "Photoshop → Plug-ins",
            TargetKind::CepExtension => t("CEP-расширение (%APPDATA%\\Adobe\\CEP\\extensions)", "CEP extension (%APPDATA%\\Adobe\\CEP\\extensions)"),
        }
    }
    /// Какие файлы относятся к этой цели (остальное из архива не копируется).
    pub fn payload_extensions(&self) -> &'static [&'static str] {
        match self {
            TargetKind::AeScripts | TargetKind::AeScriptUiPanels | TargetKind::PsScripts => &[".jsx", ".jsxbin"],
            TargetKind::AePlugins => &[".aex"],
            TargetKind::AePresets => &[".ffx"],
            TargetKind::PsPlugins => &[".8bf"],
            TargetKind::CepExtension => &[".xml"],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginTarget {
    pub kind: TargetKind,
    /// Версии редактора, для которых предназначен ресурс; пусто — любая установленная.
    pub versions: Vec<String>,
}

impl Default for PluginTarget {
    fn default() -> Self {
        PluginTarget { kind: TargetKind::AeScriptUiPanels, versions: vec![] }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ReviewItem {
    /// Поле конфигурации: method, installer, portableExe, target, detection, author, kind, version, files.
    pub field: String,
    pub reason: String,
}

/// Признаки установки, которые удалось вывести из поста.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct AutoDetection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uninstall_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Recipe {
    pub method: InstallMethod,
    /// Установщик: имя файла поста или относительный путь внутри архива.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installer: Option<String>,
    /// Главный EXE portable-версии (относительно папки распаковки).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portable_exe: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<PluginTarget>,
    pub detection: AutoDetection,
    /// files, portable, uninstall, none — какой проверкой подтверждается установка.
    pub detection_strategy: String,
    pub notes: Vec<String>,
    pub review: Vec<ReviewItem>,
}

impl Recipe {
    fn review(&mut self, field: &str, reason: impl Into<String>) {
        let reason = reason.into();
        if !self.review.iter().any(|r| r.field == field && r.reason == reason) {
            self.review.push(ReviewItem { field: field.into(), reason });
        }
    }
    pub fn needs_review(&self, field: &str) -> bool {
        self.review.iter().any(|r| r.field == field)
    }
}

/// Описание стратегии проверки для админки.
pub fn detection_title(strategy: &str) -> &'static str {
    match strategy {
        "files" => t("Файлы плагина в папке редактора", "Plugin files in the editor folder"),
        "portable" => t("Главный EXE в выбранной папке", "Main EXE in the chosen folder"),
        "uninstall" => t("Запись в «Установленных приложениях»", "Entry in “Installed apps”"),
        "exe" => t("Файл программы (и его версия)", "Program file (and its version)"),
        "registry" => t("Ключ реестра", "Registry key"),
        _ => t("Не определена — установку нельзя подтвердить", "Not set — the installation cannot be confirmed"),
    }
}

#[derive(Debug, Clone, Default)]
pub struct RecipeInput<'a> {
    pub post_text: &'a str,
    pub files: &'a [&'a str],
    /// Имена файлов внутри архивов, если известны (иначе — пусто).
    pub inner: &'a [&'a str],
    /// Тип карточки: Program, Plugin, Script, Extension, Preset…
    pub resource_type: Option<&'a str>,
    /// Редактор карточки: After Effects, Photoshop…
    pub application: Option<&'a str>,
}

#[derive(Debug, Clone)]
pub struct Analysis {
    pub build: BuildInfo,
    pub plan: PackagePlan,
    pub recipe: Recipe,
}

fn has_ext(name: &str, ext: &str) -> bool {
    name.to_lowercase().ends_with(ext)
}

static AE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bafter\s*effects\b|\bAE\b").unwrap());
static PS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bphotoshop\b").unwrap());
static PANEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)scriptui|\bpanels?\b|панел|window\s*(?:>|→|->)|окно\s*(?:>|→|->)").unwrap());
static MENU_SCRIPTS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)file\s*(?:>|→|->)\s*scripts|файл\s*(?:>|→|->)\s*(?:сценарии|скрипты)|run\s+script\s+file").unwrap());
static EDITOR_YEARS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:CC\s*)?((?:20)\d{2})").unwrap());

/// Какая программа-редактор подразумевается: из поля карточки, иначе из текста.
fn editor_of(application: Option<&str>, text: &str) -> Option<&'static str> {
    let app = application.unwrap_or("").to_lowercase();
    if app.contains("after effects") {
        return Some("ae");
    }
    if app.contains("photoshop") {
        return Some("ps");
    }
    if AE.is_match(text) {
        Some("ae")
    } else if PS.is_match(text) {
        Some("ps")
    } else {
        None
    }
}

/// Папка установки, названная в посте: «Установка (AE): C:\Program Files\Adobe\Adobe After
/// Effects <версия>\Support Files\Plug-ins\». Документированные папки редакторов — и только они.
pub fn path_hint(text: &str) -> Option<TargetKind> {
    static SCRIPTUI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)scriptui\s*panels").unwrap());
    static AE_PLUGINS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)support\s*files[\\/]+plug-?ins").unwrap());
    static AE_SCRIPTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)support\s*files[\\/]+scripts").unwrap());
    static CEP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)cep[\\/]+extensions").unwrap());
    static PS_SCRIPTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)presets[\\/]+scripts").unwrap());
    static PS_PLUGINS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)photoshop[^\n]*[\\/]+plug-?ins").unwrap());
    static AE_PRESETS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)user\s*presets").unwrap());
    if SCRIPTUI.is_match(text) {
        Some(TargetKind::AeScriptUiPanels)
    } else if CEP.is_match(text) {
        Some(TargetKind::CepExtension)
    } else if AE_PLUGINS.is_match(text) {
        Some(TargetKind::AePlugins)
    } else if AE_SCRIPTS.is_match(text) {
        Some(TargetKind::AeScripts)
    } else if PS_SCRIPTS.is_match(text) {
        Some(TargetKind::PsScripts)
    } else if PS_PLUGINS.is_match(text) {
        Some(TargetKind::PsPlugins)
    } else if AE_PRESETS.is_match(text) {
        Some(TargetKind::AePresets)
    } else {
        None
    }
}

/// Цель для плагина или скрипта — по расширениям файлов и редактору. None — не плагин.
fn plugin_target(input: &RecipeInput, recipe: &mut Recipe) -> Option<TargetKind> {
    let names: Vec<&str> = input.files.iter().chain(input.inner.iter()).copied().collect();
    let any = |ext: &str| names.iter().any(|n| has_ext(n, ext));
    let editor = editor_of(input.application, input.post_text);
    let kind_hint = input.resource_type.unwrap_or("").to_lowercase();
    if any(".zxp") {
        recipe.review("target", "ZXP ставится распаковкой в папку CEP-расширений; подпись расширения проверит сам редактор.");
        return Some(TargetKind::CepExtension);
    }
    // Папка с CSXS/manifest.xml — расширение CEP (панель HTML), даже если внутри есть .jsx
    if input.inner.iter().any(|n| n.to_lowercase().replace('\\', "/").ends_with("csxs/manifest.xml")) {
        return Some(TargetKind::CepExtension);
    }
    if any(".aex") {
        return Some(TargetKind::AePlugins);
    }
    if any(".8bf") {
        return Some(TargetKind::PsPlugins);
    }
    if any(".ffx") {
        return Some(TargetKind::AePresets);
    }
    let script = any(".jsx") || any(".jsxbin");
    // Папка из текста поста: файлы плагина ещё не видны (архив не прочитан), но автор
    // поста прямо написал, куда их класть
    if let Some(hint) = path_hint(input.post_text) {
        let matches_files = match hint {
            TargetKind::AeScripts | TargetKind::AeScriptUiPanels | TargetKind::PsScripts => script || input.inner.is_empty(),
            _ => !script || input.inner.is_empty(),
        };
        if matches_files {
            if input.inner.is_empty() {
                recipe.review("target", format!("Папка установки взята из текста поста: {}.", hint.title()));
            }
            return Some(hint);
        }
    }
    let plugin_like = matches!(kind_hint.as_str(), "plugin" | "script" | "extension" | "preset");
    if !script && !plugin_like {
        return None;
    }
    match (editor, kind_hint.as_str(), script) {
        (Some("ps"), "plugin", false) => {
            recipe.review("target", "Состав архива неизвестен: ожидаются файлы .8bf.");
            Some(TargetKind::PsPlugins)
        }
        (Some("ps"), _, _) => Some(TargetKind::PsScripts),
        (Some("ae"), "plugin", false) => {
            recipe.review("target", "Состав архива неизвестен: ожидаются файлы .aex.");
            Some(TargetKind::AePlugins)
        }
        (Some("ae"), "preset", false) => Some(TargetKind::AePresets),
        (Some("ae"), "extension", false) => {
            recipe.review("target", "Состав архива неизвестен: ожидается CEP-расширение.");
            Some(TargetKind::CepExtension)
        }
        (Some("ae"), _, _) => {
            // Панель или обычный сценарий: решает текст поста, иначе — на проверку
            if MENU_SCRIPTS.is_match(input.post_text) {
                Some(TargetKind::AeScripts)
            } else {
                if !PANEL.is_match(input.post_text) {
                    recipe.review("target", "Пост не уточняет, панель это или сценарий: выбрана папка ScriptUI Panels (скрипт доступен из меню «Окно»).");
                }
                Some(TargetKind::AeScriptUiPanels)
            }
        }
        _ => {
            recipe.review("target", "Не удалось определить редактор: укажите приложение карточки.");
            None
        }
    }
}

/// Установщик среди имён файлов архива — без угадывания: только явный и единственный.
pub fn pick_installer(inner: &[&str]) -> Result<String, Vec<String>> {
    let candidates: Vec<&str> =
        inner.iter().copied().filter(|n| (has_ext(n, ".exe") || has_ext(n, ".msi")) && !build_info::is_forbidden_executable(n)).collect();
    let stem = |n: &str| {
        let file = n.rsplit(['/', '\\']).next().unwrap_or(n);
        file.rsplit_once('.').map(|(s, _)| s).unwrap_or(file).chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase()
    };
    let depth = |n: &str| n.split(['/', '\\']).count();
    // Запускатель репака (меню установки сборки) главнее вложенного Set-up.exe дистрибутива
    let launchers: Vec<&str> = candidates.iter().copied().filter(|n| ["autoplay", "autorun"].contains(&stem(n).as_str())).collect();
    if launchers.len() == 1 {
        return Ok(launchers[0].replace('\\', "/"));
    }
    let strong: Vec<&str> =
        candidates.iter().copied().filter(|n| has_ext(n, ".msi") || ["setup", "install", "installer"].contains(&stem(n).as_str())).collect();
    let pool = if strong.is_empty() { candidates.clone() } else { strong };
    let min = pool.iter().map(|n| depth(n)).min().unwrap_or(0);
    let top: Vec<&str> = pool.into_iter().filter(|n| depth(n) == min).collect();
    if top.len() == 1 {
        Ok(top[0].replace('\\', "/"))
    } else {
        Err(top.iter().map(|s| s.to_string()).collect())
    }
}

/// Составляет конфигурацию по посту.
pub fn generate(input: &RecipeInput) -> Analysis {
    let build = build_info::analyze(input.post_text, input.files, input.inner);
    // Активаторы и скрипты в план не попадают: запускать их движок не будет
    let usable: Vec<&str> = input.files.iter().copied().filter(|n| !build_info::is_forbidden_executable(n)).collect();
    let p = plan(&usable, "auto", None);
    let mut recipe = Recipe::default();
    let product_version = match (&build.product, &build.version) {
        (Some(p), Some(v)) => Some(format!("{p} {v}")),
        _ => None,
    };

    if let Some(block) = build.blocked() {
        recipe.method = InstallMethod::Manual;
        recipe.detection_strategy = "none".into();
        recipe.review("method", format!("Автоматическая установка заблокирована: «{}» — {}", block.file, block.reason));
        return Analysis { build, plan: p, recipe };
    }
    for f in &build.findings {
        recipe.notes.push(format!("«{}»: {}", f.file, f.reason));
    }
    if matches!(build.kind, BuildKind::Repack | BuildKind::Modified | BuildKind::Unknown) {
        recipe.notes.push(format!("{}: перед запуском установщика Editor Helper покажет подпись и SHA-256 файла.", build.label()));
    }
    for field in &build.uncertain {
        let reason = match field.as_str() {
            "author" => "Источники называют разных авторов сборки.",
            "kind" => "Пост противоречит сам себе в типе сборки.",
            "product" => "Название продукта не найдено в посте.",
            _ => "Версия не найдена в посте.",
        };
        recipe.review(field, reason);
    }

    // Файлы из папок кряков и активаторов внутри архива не ставятся ни копированием, ни запуском
    let inner_ok: Vec<&str> = input.inner.iter().copied().filter(|n| !build_info::is_forbidden_executable(n)).collect();
    let clean = RecipeInput { inner: &inner_ok, ..input.clone() };
    let input = &clean;
    let target = plugin_target(input, &mut recipe);
    // Состав архива известен: в нём только установщик и нет файлов плагина — ставится установщиком
    let inner_payload = target.is_some_and(|t| input.inner.iter().any(|n| t.payload_extensions().iter().any(|e| has_ext(n, e)) || has_ext(n, ".zxp")));
    let inner_installer = input.inner.iter().any(|n| (has_ext(n, ".exe") || has_ext(n, ".msi")) && !build_info::is_forbidden_executable(n));
    let target = if !input.inner.is_empty() && !inner_payload && inner_installer {
        recipe.review.retain(|r| r.field != "target");
        None
    } else {
        target
    };
    let single_installer = p.scenario == PackageScenario::SingleInstaller;
    let archives = matches!(p.scenario, PackageScenario::SingleArchive | PackageScenario::MultiVolume | PackageScenario::IndependentArchives);
    let loose_payload = target.is_some_and(|t| usable.iter().any(|n| t.payload_extensions().iter().any(|e| has_ext(n, e)) || has_ext(n, ".zxp")));

    if let (Some(kind), false) = (target, single_installer) {
        // ---------- плагин или скрипт: копирование в папку редактора
        recipe.method = InstallMethod::Copy;
        let years: Vec<String> = EDITOR_YEARS.captures_iter(input.post_text).map(|c| c[1].to_string()).collect();
        let mut versions: Vec<String> = vec![];
        for y in years {
            if !versions.contains(&y) {
                versions.push(y);
            }
        }
        recipe.target = Some(PluginTarget { kind, versions });
        recipe.detection_strategy = "files".into();
        if archives && input.inner.is_empty() {
            recipe.review("files", "Состав архива не проверен: при установке копируются только файлы плагина/скрипта, остальное остаётся в папке загрузки.");
        }
        if !archives && !loose_payload {
            recipe.method = InstallMethod::Manual;
            recipe.detection_strategy = "none".into();
            recipe.review("method", p.problem.clone().unwrap_or_else(|| "В посте нет файлов плагина или скрипта.".into()));
        }
    } else if build.kind == BuildKind::Portable && (single_installer || archives) {
        // ---------- portable: в папку пользователя, без запуска установщика
        recipe.method = InstallMethod::Portable;
        recipe.detection_strategy = "portable".into();
        if single_installer {
            recipe.portable_exe = p.installer.clone();
        } else if let Ok(exe) = pick_portable_exe(input.inner, build.product.as_deref()) {
            recipe.portable_exe = Some(exe);
        } else {
            recipe.review("portableExe", "Главный EXE определится после распаковки; если их несколько, Editor Helper спросит пользователя.");
        }
    } else if p.scenario != PackageScenario::Unsupported {
        // ---------- установщик (нехватку томов покажет проверка файлов ниже)
        recipe.method = InstallMethod::Installer;
        if single_installer {
            recipe.installer = p.installer.clone();
        } else if !input.inner.is_empty() {
            match pick_installer(input.inner) {
                Ok(path) => recipe.installer = Some(path),
                Err(list) if list.is_empty() => {
                    recipe.method = InstallMethod::Manual;
                    recipe.review("installer", "В архиве нет установщика .exe/.msi.");
                }
                Err(list) => recipe.review("installer", format!("В архиве несколько возможных установщиков: {}.", list.join(", "))),
            }
        } else {
            recipe.review(
                "installer",
                "Путь к установщику внутри архива не проверен: при установке ищется setup/install; если вариантов несколько, выбирает пользователь.",
            );
        }
        if let Some(name) = &product_version {
            recipe.detection.uninstall_name = Some(name.clone());
            recipe.detection_strategy = "uninstall".into();
            recipe.review(
                "detection",
                format!("Имя «{name}» в «Установленных приложениях» предположено по названию; после первой установки Editor Helper запомнит настоящую запись."),
            );
            // Номер сборки из поста ограничивает версию: 2020 и 2024 не спутаются
            if let Some(major) = build.build_number.as_deref().and_then(|b| b.split('.').next()).and_then(|m| m.parse::<u32>().ok()) {
                recipe.detection.min_version = Some(format!("{major}.0"));
                recipe.detection.max_version = Some(format!("{}.0", major + 1));
            }
        } else {
            recipe.detection_strategy = "none".into();
            recipe.review("detection", "Нет названия и версии продукта: установку нельзя подтвердить, пока не задана проверка.");
        }
    } else {
        // ---------- автоматически нельзя
        recipe.method = InstallMethod::Manual;
        recipe.detection_strategy = "none".into();
        recipe.review("method", p.problem.clone().unwrap_or_else(|| "Не удалось определить способ установки.".into()));
    }
    let nested = input.inner.iter().any(|n| [".rar", ".zip", ".7z"].iter().any(|ext| has_ext(n, ext)));
    if archives && nested && !inner_payload && !inner_installer {
        recipe.method = InstallMethod::Manual;
        recipe.installer = None;
        recipe.target = None;
        recipe.detection_strategy = "none".into();
        recipe.review(
            "method",
            "Внутри находится другой архив: распакуйте его и следуйте инструкции. Автоматическая установка вложенного пакета не подтверждена.",
        );
    }
    if p.problem.is_some() && matches!(recipe.method, InstallMethod::Installer | InstallMethod::Portable) {
        recipe.review("files", p.problem.clone().unwrap_or_default());
    }
    if recipe.method != InstallMethod::Copy {
        recipe.review.retain(|r| r.field != "target");
    }
    Analysis { build, plan: p, recipe }
}

/// Главный EXE portable-архива: единственный EXE верхнего уровня или EXE с именем продукта.
pub fn pick_portable_exe(inner: &[&str], product: Option<&str>) -> Result<String, Vec<String>> {
    let exes: Vec<&str> = inner.iter().copied().filter(|n| has_ext(n, ".exe") && !build_info::is_forbidden_executable(n)).collect();
    if exes.is_empty() {
        return Err(vec![]);
    }
    let depth = |n: &str| n.split(['/', '\\']).count();
    let min = exes.iter().map(|n| depth(n)).min().unwrap_or(0);
    let top: Vec<&str> = exes.iter().copied().filter(|n| depth(n) == min).collect();
    if top.len() == 1 {
        return Ok(top[0].replace('\\', "/"));
    }
    if let Some(key) = product.map(build_info::product_key).filter(|k| !k.is_empty()) {
        let squash = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
        let named: Vec<&str> = top
            .iter()
            .copied()
            .filter(|n| {
                let file = n.rsplit(['/', '\\']).next().unwrap_or(n);
                squash(file.rsplit_once('.').map(|(s, _)| s).unwrap_or(file)) == squash(&key)
            })
            .collect();
        if named.len() == 1 {
            return Ok(named[0].replace('\\', "/"));
        }
    }
    Err(top.iter().map(|s| s.to_string()).collect())
}
