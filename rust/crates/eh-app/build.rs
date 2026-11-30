// Сборка интерфейса: компиляция Slint с встроенным русским переводом, ресурсы Windows.

include!("src/strings_table.rs");

fn po_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

/// Русский .po для `@tr(...)` из общей таблицы строк. Ключи из разметки без перевода
/// выводятся предупреждением сборки, чтобы ни одна надпись не осталась английской.
fn write_translations(out: &std::path::Path) -> std::path::PathBuf {
    let root = out.join("lang");
    let dir = root.join("ru").join("LC_MESSAGES");
    std::fs::create_dir_all(&dir).expect("папка переводов");
    let mut po = String::from("msgid \"\"\nmsgstr \"\"\n\"Content-Type: text/plain; charset=UTF-8\\n\"\n\"Language: ru\\n\"\n\"Plural-Forms: nplurals=3; plural=(n%10==1 && n%100!=11 ? 0 : n%10>=2 && n%10<=4 && (n%100<10 || n%100>=20) ? 1 : 2);\\n\"\n\n");
    for (key, value) in RU {
        po.push_str(&format!("msgid \"{}\"\nmsgstr \"{}\"\n\n", po_escape(key), po_escape(value)));
    }
    // Slint следит за .po (rerun-if-changed). Если перезаписывать его на каждом запуске, файл
    // всегда «новее» запуска и интерфейс пересобирается при любой сборке, даже без изменений.
    // Поэтому пишем только при отличии и ставим время таблицы строк, из которой он сделан.
    let po_path = dir.join(format!("{}.po", std::env::var("CARGO_PKG_NAME").unwrap()));
    if std::fs::read_to_string(&po_path).ok().as_deref() != Some(po.as_str()) {
        std::fs::write(&po_path, &po).expect("запись .po");
    }
    if let Ok(source) = std::fs::metadata("src/strings_table.rs").and_then(|m| m.modified()) {
        if let Ok(file) = std::fs::File::options().write(true).open(&po_path) {
            let _ = file.set_modified(source);
        }
    }

    let known: std::collections::HashSet<&str> = RU.iter().map(|(k, _)| *k).collect();
    let re = regex_lite_tr();
    for entry in std::fs::read_dir("ui").expect("папка ui").flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "slint") {
            println!("cargo:rerun-if-changed={}", path.display());
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            for key in re(&text) {
                if !known.contains(key.as_str()) {
                    println!("cargo:warning=нет перевода для @tr(\"{key}\") в {}", path.display());
                }
            }
        }
    }
    root
}

/// Достаёт ключи `@tr("...")` без зависимостей от regex
fn regex_lite_tr() -> impl Fn(&str) -> Vec<String> {
    |text: &str| {
        let mut keys = Vec::new();
        let mut rest = text;
        while let Some(pos) = rest.find("@tr(\"") {
            rest = &rest[pos + 5..];
            let mut key = String::new();
            let mut chars = rest.char_indices();
            let mut end = rest.len();
            while let Some((i, c)) = chars.next() {
                match c {
                    '\\' => {
                        // Экранирование Slint: \n — перевод строки, остальное — сам символ
                        if let Some((_, n)) = chars.next() {
                            key.push(if n == 'n' { '\n' } else { n });
                        }
                    }
                    '"' => {
                        end = i + 1;
                        break;
                    }
                    _ => key.push(c),
                }
            }
            keys.push(key);
            rest = &rest[end..];
        }
        keys
    }
}

fn main() {
    println!("cargo:rerun-if-changed=src/strings_table.rs");
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let translations = write_translations(&out);
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent-dark".into())
        .with_bundled_translations(translations)
        .with_default_translation_context(slint_build::DefaultTranslationContext::None)
        // Сценарные проверки ищут элементы по подписям — нужна отладочная информация
        .with_debug_info(std::env::var_os("CARGO_FEATURE_UI_SCRIPT").is_some());
    slint_build::compile_with_config("ui/app.slint", config).expect("Slint UI");
    // Иконка exe и манифест (DPI per-monitor v2, обычные права)
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=res/app.rc");
        println!("cargo:rerun-if-changed=res/app.manifest");
        println!("cargo:rerun-if-changed=res/app.ico");
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
            // windres передаёт пути препроцессору без кавычек, а в пути проекта есть пробелы:
            // запускаем его из папки res с относительным именем файла
            let obj = out.join("app-res.o");
            let status =
                std::process::Command::new("windres").current_dir("res").args(["app.rc", "-O", "coff", "-o"]).arg(&obj).status().expect("windres из MinGW");
            assert!(status.success(), "windres не собрал ресурсы");
            println!("cargo:rustc-link-arg-bins={}", obj.display());
        } else {
            embed_resource::compile("res/app.rc", embed_resource::NONE).manifest_required().expect("ресурсы Windows");
        }
    }
}
