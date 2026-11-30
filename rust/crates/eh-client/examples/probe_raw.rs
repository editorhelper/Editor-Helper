fn main() {
    let fx = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../Editor Helper Client/tests/EditorHelper.Tests/Fixtures/Packages");
    let first = fx.join(std::env::var("ARC").unwrap_or("Two.part1.rar".into()));
    let out = std::env::temp_dir().join("eh-raw-out");
    let _ = std::fs::remove_dir_all(&out);
    let threaded = std::env::var("THREAD").is_ok();
    let work = move || {
        let mut a = unrar::Archive::new(&first).open_for_processing().unwrap();
        let mut n = 0;
        while let Some(h) = a.read_header().unwrap() {
            let name = h.entry().filename.clone();
            a = if h.entry().is_file() { h.extract_with_base(&out).unwrap() } else { h.skip().unwrap() };
            n += 1;
            eprintln!("ok {}", name.display());
        }
        n
    };
    let n = if threaded { std::thread::spawn(work).join().unwrap() } else { work() };
    println!("entries: {n}");
}
