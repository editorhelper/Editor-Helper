// Версия продукта берётся у приложения: установщик и EditorHelper.exe всегда одной версии.
// Интерфейс установщика на Slint использует тему и виджеты приложения (crates/eh-app/ui).

fn main() {
    let app_toml = std::path::Path::new("../eh-app/Cargo.toml");
    println!("cargo:rerun-if-changed={}", app_toml.display());
    let text = std::fs::read_to_string(app_toml).expect("crates/eh-app/Cargo.toml");
    let version =
        text.lines().find_map(|l| l.trim().strip_prefix("version = \"").and_then(|v| v.strip_suffix('"'))).expect("version в crates/eh-app/Cargo.toml");
    println!("cargo:rustc-env=EH_PRODUCT_VERSION={version}");

    let config = slint_build::CompilerConfiguration::new().with_style("fluent-dark".into()).with_include_paths(vec![std::path::PathBuf::from("../eh-app/ui")]);
    slint_build::compile_with_config("ui/setup.slint", config).expect("Slint UI установщика");

    // Значок EXE (тот же котик, что у приложения) и манифест: обычные права, DPI per-monitor v2
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        for f in ["res/setup.rc", "res/setup.ico", "res/setup.manifest"] {
            println!("cargo:rerun-if-changed={f}");
        }
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
            // windres не берёт пути с пробелами в кавычки: запуск из папки res с относительным именем
            let obj = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("setup-res.o");
            let status = std::process::Command::new("windres").current_dir("res").args(["setup.rc", "-O", "coff", "-o"]).arg(&obj).status().expect("windres из MinGW");
            assert!(status.success(), "windres не собрал ресурсы установщика");
            // Только для EditorHelperSetup.exe: у eh-pack свой значок не нужен
            println!("cargo:rustc-link-arg-bin=EditorHelperSetup={}", obj.display());
        } else {
            embed_resource::compile_for("res/setup.rc", ["EditorHelperSetup"], embed_resource::NONE).manifest_required().expect("ресурсы Windows");
        }
    }
}
