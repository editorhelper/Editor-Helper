//! Обложка по названию программы: `eh-cover "Adobe Photoshop" out.jpg`.
//! Слои по отдельности (для проверки композиции): `eh-cover --layers "Adobe Photoshop" папка`.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        // Проверка новой иконки до того, как она попала в набор
        [flag, icon, brand, name, out] if flag == "--icon" => {
            let png = std::fs::read(icon).expect("иконка");
            let spec = eh_cover::CoverSpec {
                icon: Some(std::borrow::Cow::Owned(png)),
                icon_key: None,
                brand: (!brand.is_empty()).then(|| brand.clone()),
                name: name.clone(),
            };
            std::fs::write(out, eh_cover::encode_jpeg(&eh_cover::render(&spec), 90)).expect("запись файла");
            println!("{out}");
        }
        [flag, title, dir] if flag == "--layers" => {
            let layers = eh_cover::render_layers(&eh_cover::spec_for(title), 1.0);
            std::fs::create_dir_all(dir).expect("папка слоёв");
            let mut n = 0;
            let mut save = |name: &str, l: &eh_cover::Layer| {
                n += 1;
                let path = format!("{dir}/{n:02}-{name}.png");
                std::fs::write(&path, eh_cover::encode_png(&l.pixmap)).expect("запись слоя");
                println!("{path}: {}x{} в ({}, {})", l.pixmap.width(), l.pixmap.height(), l.x, l.y);
            };
            for (name, l) in [("glow", &layers.glow), ("far", &layers.far), ("stars", &layers.stars)] {
                if let Some(l) = l {
                    save(name, l);
                }
            }
            for (i, l) in layers.ribbons.iter().enumerate() {
                save(&format!("ribbon{i}"), l);
            }
            for (name, l) in [
                ("tile-back", &layers.tile_back),
                ("halo", &layers.halo),
                ("tile", &layers.tile),
                ("glyph", &layers.glyph),
                ("rim", &layers.rim),
                ("divider", &layers.divider),
                ("brand", &layers.brand),
            ] {
                if let Some(l) = l {
                    save(name, l);
                }
            }
            for (i, l) in layers.lines.iter().enumerate() {
                save(&format!("line{i}"), l);
            }
            std::fs::write(format!("{dir}/sparkle.png"), eh_cover::encode_png(&layers.sparkle)).expect("искра");
            std::fs::write(format!("{dir}/composed.png"), eh_cover::encode_png(&layers.compose())).expect("обложка");
        }
        [title, out] => {
            let bytes = eh_cover::cover_jpeg(title);
            std::fs::write(out, &bytes).expect("запись файла");
            println!("{out}: {} КБ", bytes.len() / 1024);
        }
        _ => {
            eprintln!("использование: eh-cover <название программы> <файл.jpg> | --layers <название> <папка>");
            std::process::exit(2);
        }
    }
}
