//! Установка скачанных ресурсов (перенос InstallationService.cs). Приложение никогда не
//! запускает скачанные EXE, BAT или PowerShell — для них показывается инструкция.
//! Скрипты и плагины копируются в папку программы, существующий файл не перезаписывается.

use std::path::{Path, PathBuf};

use crate::model::{InstallationType, Resource, ResourceType};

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
    match resource.application.as_str() {
        "After Effects" if resource.resource_type() == ResourceType::Script => "After Effects script\n\n1. Close After Effects.\n2. Copy the .jsx file to:\n   C:\\Program Files\\Adobe\\Adobe After Effects\\Support Files\\Scripts\\ScriptUI Panels\n3. Start After Effects.\n4. Open it from the Window menu.\n\nTip: if the folder is protected, copy the script to\n   Documents\\Adobe\\After Effects\\[version]\\Scripts\\ScriptUI Panels instead.".into(),
        "After Effects" => "After Effects plugin\n\n1. Close After Effects.\n2. Extract the archive to a shared plug-ins folder, for example:\n   C:\\Program Files\\Adobe\\Common\\Plug-ins\\[version]\\MediaCore\n3. Start After Effects.\n4. The effect appears in the Effects menu.\n\nRead the archive's own readme first — folder layout differs between plugins.".into(),
        "Premiere Pro" if resource.resource_type() == ResourceType::Preset => "Premiere Pro preset\n\n1. Close Premiere Pro.\n2. Copy the preset files to:\n   Documents\\Adobe\\Premiere Pro\\[version]\\Presets\n3. Start Premiere Pro.\n4. Presets appear in the Effects panel.".into(),
        "Premiere Pro" => "Premiere Pro plugin\n\n1. Close Premiere Pro.\n2. Extract the archive to:\n   C:\\Program Files\\Adobe\\Common\\Plug-ins\\[version]\\MediaCore\n3. Start Premiere Pro.".into(),
        "Photoshop" => "Photoshop resource\n\n1. Close Photoshop.\n2. Extract the archive to the matching folder:\n   Actions  -> Presets\\Actions\n   Brushes  -> Presets\\Brushes\n   Filters  -> Plug-ins\n3. Start Photoshop and enable the resource from the relevant panel.".into(),
        _ => "Follow the instructions included with the resource.".into(),
    }
}

fn installer_instructions(resource: &Resource, file: &str) -> String {
    let has_folder = Path::new(file).parent().is_some();
    format!(
        "This resource is installed with its own installer.\n\nEditor Helper does not run downloaded executables automatically — you start the installer yourself so you stay in control.\n\n1. Check the file against the source you downloaded it from.\n2. The file is here:\n   {file}\n3. Run it manually and follow its instructions.\n4. Restart {} afterwards.\n\n{}",
        resource.application,
        if has_folder { "You can open the folder from the button below.\n" } else { "" }
    )
}

/// Копирование файла в папку программы Adobe; существующий файл не перезаписывается.
pub fn install_to_folder(resource: &Resource, source: &Path, target_folder: &Path) -> InstallationResult {
    if !target_folder.is_dir() {
        return InstallationResult { success: false, message: format!("Folder does not exist:\n{}", target_folder.display()), ..Default::default() };
    }
    let name = source.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let target = target_folder.join(&name);
    if target.exists() {
        return InstallationResult {
            success: false,
            message: format!(
                "A file named \"{name}\" already exists in the target folder.\n\nRemove or rename it first, so an existing file is never overwritten silently."
            ),
            ..Default::default()
        };
    }
    match std::fs::copy(source, &target) {
        Ok(_) => InstallationResult {
            success: true,
            installed_path: Some(target.display().to_string()),
            message: format!("Installed:\n{}\n\nRestart {} to apply the changes.", target.display(), resource.application),
            ..Default::default()
        },
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => InstallationResult {
            success: false,
            message: "Access denied. Try running Editor Helper as administrator, or install the resource manually.".into(),
            ..Default::default()
        },
        Err(e) => InstallationResult { success: false, message: format!("Could not copy the file: {e}"), ..Default::default() },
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
            None => manual("The installation folder could not be determined automatically."),
        },
        InstallationType::Script => match scripts_folder(&resource.application) {
            Some(f) => install_to_folder(resource, Path::new(downloaded), &f),
            None => manual("The scripts folder could not be located."),
        },
        InstallationType::Installer | InstallationType::Extension => InstallationResult {
            success: true,
            requires_manual_steps: true,
            message: "This resource ships with its own installer, which Editor Helper will not run for you.".into(),
            instructions: Some(installer_instructions(resource, downloaded)),
            ..Default::default()
        },
        InstallationType::Manual => manual("This resource is installed manually."),
    }
}

/// Показать файл в Проводнике.
pub fn open_in_explorer(path: &str) {
    if Path::new(path).exists() {
        let _ = std::process::Command::new("explorer.exe").arg(format!("/select,{path}")).spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_never_overwrites_and_executables_are_not_run() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("tool.jsx");
        std::fs::write(&src, b"x").unwrap();
        let target = d.path().join("Scripts");
        std::fs::create_dir_all(&target).unwrap();
        let r = Resource { application: "After Effects".into(), ..Default::default() };
        assert!(install_to_folder(&r, &src, &target).success);
        let again = install_to_folder(&r, &src, &target);
        assert!(!again.success && again.message.contains("already exists"));
        assert!(!install_to_folder(&r, &src, &d.path().join("nope")).success);
        let exe = Resource { installation_type: InstallationType::Installer, application: "Photoshop".into(), ..Default::default() };
        let res = install_resource(&exe, "C:\\x\\setup.exe");
        assert!(res.requires_manual_steps && res.instructions.unwrap().contains("C:\\x\\setup.exe"));
    }
}
