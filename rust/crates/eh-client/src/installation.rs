//! Установка скачанных ресурсов (перенос InstallationService.cs). Приложение никогда не
//! запускает скачанные EXE, BAT или PowerShell — для них показывается инструкция.
//! Скрипты и плагины копируются в папку программы, существующий файл не перезаписывается.

use std::path::{Path, PathBuf};

use crate::lang::t;
use crate::model::{InstallationType, Resource, ResourceType};
use crate::tf;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct InstallationResult {
    pub success: bool,
    pub message: String,
    pub instructions: Option<String>,
    pub installed_path: Option<String>,
    pub requires_manual_steps: bool,
}

fn program_files() -> PathBuf {
    std::env::var("ProgramFiles").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from(r"C:\Program Files"))
}

pub fn suggested_folder(application: &str) -> Option<PathBuf> {
    let pf = program_files();
    match application {
        "After Effects" => Some(pf.join("Adobe").join("Adobe After Effects").join("Support Files").join("Plugins")),
        "Premiere Pro" => Some(pf.join("Adobe").join("Adobe Premiere Pro").join("Plugins")),
        "Photoshop" => Some(pf.join("Adobe").join("Adobe Photoshop").join("Plug-ins")),
        _ => None,
    }
}

fn scripts_folder(application: &str) -> Option<PathBuf> {
    let pf = program_files();
    match application {
        "After Effects" => Some(pf.join("Adobe").join("Adobe After Effects").join("Support Files").join("Scripts").join("ScriptUI Panels")),
        "Premiere Pro" => Some(pf.join("Adobe").join("Adobe Premiere Pro").join("Scripts")),
        _ => None,
    }
}

pub fn manual_instructions(resource: &Resource) -> String {
    let script = resource.resource_type() == ResourceType::Script;
    match resource.application.as_str() {
        "After Effects" if script => t(
            "Скрипт After Effects\n\n1. Закройте After Effects.\n2. Скопируйте файл .jsx в папку:\n   C:\\Program Files\\Adobe\\Adobe After Effects\\Support Files\\Scripts\\ScriptUI Panels\n3. Запустите After Effects.\n4. Откройте скрипт из меню Window.\n\nСовет: если папка защищена, скопируйте скрипт в\n   Documents\\Adobe\\After Effects\\[version]\\Scripts\\ScriptUI Panels",
            "After Effects script\n\n1. Close After Effects.\n2. Copy the .jsx file to:\n   C:\\Program Files\\Adobe\\Adobe After Effects\\Support Files\\Scripts\\ScriptUI Panels\n3. Start After Effects.\n4. Open it from the Window menu.\n\nTip: if the folder is protected, copy the script to\n   Documents\\Adobe\\After Effects\\[version]\\Scripts\\ScriptUI Panels",
        ),
        "After Effects" => t(
            "Плагин After Effects\n\n1. Закройте After Effects.\n2. Распакуйте архив в общую папку плагинов, например:\n   C:\\Program Files\\Adobe\\Common\\Plug-ins\\[version]\\MediaCore\n3. Запустите After Effects.\n4. Эффект появится в меню Effects.\n\nСначала прочитайте readme из архива: у разных плагинов разная структура папок.",
            "After Effects plugin\n\n1. Close After Effects.\n2. Extract the archive to a shared plug-ins folder, for example:\n   C:\\Program Files\\Adobe\\Common\\Plug-ins\\[version]\\MediaCore\n3. Start After Effects.\n4. The effect appears in the Effects menu.\n\nRead the archive's own readme first — folder layout differs between plugins.",
        ),
        "Premiere Pro" if resource.resource_type() == ResourceType::Preset => t(
            "Пресет Premiere Pro\n\n1. Закройте Premiere Pro.\n2. Скопируйте файлы пресета в папку:\n   Documents\\Adobe\\Premiere Pro\\[version]\\Presets\n3. Запустите Premiere Pro.\n4. Пресеты появятся на панели Effects.",
            "Premiere Pro preset\n\n1. Close Premiere Pro.\n2. Copy the preset files to:\n   Documents\\Adobe\\Premiere Pro\\[version]\\Presets\n3. Start Premiere Pro.\n4. Presets appear in the Effects panel.",
        ),
        "Premiere Pro" => t(
            "Плагин Premiere Pro\n\n1. Закройте Premiere Pro.\n2. Распакуйте архив в папку:\n   C:\\Program Files\\Adobe\\Common\\Plug-ins\\[version]\\MediaCore\n3. Запустите Premiere Pro.",
            "Premiere Pro plugin\n\n1. Close Premiere Pro.\n2. Extract the archive to:\n   C:\\Program Files\\Adobe\\Common\\Plug-ins\\[version]\\MediaCore\n3. Start Premiere Pro.",
        ),
        "Photoshop" => t(
            "Ресурс Photoshop\n\n1. Закройте Photoshop.\n2. Распакуйте архив в подходящую папку:\n   Actions  -> Presets\\Actions\n   Brushes  -> Presets\\Brushes\n   Filters  -> Plug-ins\n3. Запустите Photoshop и включите ресурс на нужной панели.",
            "Photoshop resource\n\n1. Close Photoshop.\n2. Extract the archive to the matching folder:\n   Actions  -> Presets\\Actions\n   Brushes  -> Presets\\Brushes\n   Filters  -> Plug-ins\n3. Start Photoshop and enable the resource from the relevant panel.",
        ),
        _ => t("Следуйте инструкции, которая идёт вместе с ресурсом.", "Follow the instructions included with the resource."),
    }
    .into()
}

fn installer_instructions(resource: &Resource, file: &str) -> String {
    let folder = if Path::new(file).parent().is_some() {
        t("Папку можно открыть кнопкой ниже.\n", "You can open the folder from the button below.\n")
    } else {
        ""
    };
    tf!(
        "У этого ресурса свой установщик.\n\nEditor Helper не запускает скачанные программы сам: установщик запускаете вы, чтобы всё оставалось под вашим контролем.\n\n1. Сверьте файл с источником, откуда он скачан.\n2. Файл лежит здесь:\n   {}\n3. Запустите его вручную и следуйте подсказкам.\n4. После этого перезапустите {}.\n\n{}",
        "This resource is installed with its own installer.\n\nEditor Helper does not run downloaded executables automatically — you start the installer yourself so you stay in control.\n\n1. Check the file against the source you downloaded it from.\n2. The file is here:\n   {}\n3. Run it manually and follow its instructions.\n4. Restart {} afterwards.\n\n{}",
        file,
        resource.application,
        folder
    )
}

/// Копирование файла в папку программы Adobe; существующий файл не перезаписывается.
pub fn install_to_folder(resource: &Resource, source: &Path, target_folder: &Path) -> InstallationResult {
    if !target_folder.is_dir() {
        return InstallationResult {
            success: false,
            message: tf!("Папки нет:\n{}", "Folder does not exist:\n{}", target_folder.display()),
            ..Default::default()
        };
    }
    let name = source.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let target = target_folder.join(&name);
    if target.exists() {
        return InstallationResult {
            success: false,
            message: tf!(
                "Файл «{name}» уже есть в папке назначения.\n\nСначала удалите или переименуйте его: Editor Helper не заменяет существующие файлы молча.",
                "A file named “{name}” already exists in the target folder.\n\nRemove or rename it first, so an existing file is never overwritten silently."
            ),
            ..Default::default()
        };
    }
    match std::fs::copy(source, &target) {
        Ok(_) => InstallationResult {
            success: true,
            installed_path: Some(target.display().to_string()),
            message: tf!(
                "Установлено:\n{}\n\nПерезапустите {}, чтобы изменения вступили в силу.",
                "Installed:\n{}\n\nRestart {} to apply the changes.",
                target.display(),
                resource.application
            ),
            ..Default::default()
        },
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => InstallationResult {
            success: false,
            message: t(
                "Нет доступа. Запустите Editor Helper от имени администратора или установите ресурс вручную.",
                "Access denied. Try running Editor Helper as administrator, or install the resource manually.",
            )
            .into(),
            ..Default::default()
        },
        Err(e) => InstallationResult {
            success: false, message: tf!("Не удалось скопировать файл: {e}", "Could not copy the file: {e}"), ..Default::default()
        },
    }
}

pub fn install_resource(resource: &Resource, downloaded: &str) -> InstallationResult {
    let manual = |message: &str| InstallationResult {
        success: true,
        requires_manual_steps: true,
        message: message.into(),
        instructions: Some(manual_instructions(resource)),
        ..Default::default()
    };
    match resource.installation_type {
        InstallationType::CopyToFolder => match suggested_folder(&resource.application) {
            Some(f) => install_to_folder(resource, Path::new(downloaded), &f),
            None => manual(t("Не удалось определить папку установки автоматически.", "The installation folder could not be determined automatically.")),
        },
        InstallationType::Script => match scripts_folder(&resource.application) {
            Some(f) => install_to_folder(resource, Path::new(downloaded), &f),
            None => manual(t("Не удалось найти папку скриптов.", "The scripts folder could not be located.")),
        },
        InstallationType::Installer | InstallationType::Extension => InstallationResult {
            success: true,
            requires_manual_steps: true,
            message: t(
                "У этого ресурса свой установщик: Editor Helper не запускает его за вас.",
                "This resource ships with its own installer, which Editor Helper will not run for you.",
            )
            .into(),
            instructions: Some(installer_instructions(resource, downloaded)),
            ..Default::default()
        },
        InstallationType::Manual => manual(t("Этот ресурс устанавливается вручную.", "This resource is installed manually.")),
    }
}

/// Показать файл в Проводнике.
pub fn open_in_explorer(path: &str) {
    if Path::new(path).exists() {
        let _ = std::process::Command::new("explorer.exe").arg(format!("/select,{path}")).spawn();
    }
}
