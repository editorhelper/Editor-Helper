fn main() {
    let fx = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../Editor Helper Client/tests/EditorHelper.Tests/Fixtures/Packages");
    let dl = std::env::temp_dir().join("eh-corrupt-dl");
    let _ = std::fs::remove_dir_all(&dl);
    std::fs::create_dir_all(&dl).unwrap();
    std::fs::copy(fx.join("Two.part1.rar"), dl.join("Two.part1.rar")).unwrap();
    let mut data = std::fs::read(fx.join("Two.part2.rar")).unwrap();
    let mid = data.len() / 2;
    if std::env::var("CORRUPT").is_ok() {
        for b in &mut data[mid..mid + 64] {
            *b ^= 0xFF;
        }
    }
    std::fs::write(dl.join("Two.part2.rar"), data).unwrap();
    let out = std::env::temp_dir().join("eh-corrupt-out");
    let _ = std::fs::remove_dir_all(&out);
    let set = eh_shared::package_plan::plan(&["Two.part1.rar", "Two.part2.rar"], "auto", None).archives[0].clone();
    println!("start");
    let stack: usize = std::env::var("STACK").ok().and_then(|s| s.parse().ok()).unwrap_or(2 * 1024 * 1024);
    let r = std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            eh_client::install::extractor::extract(
                &set,
                &dl,
                &out,
                0,
                1,
                &|p| eprintln!("{} / {}", p.bytes, p.total_bytes),
                &eh_client::cancel::CancelFlag::default(),
            )
        })
        .unwrap()
        .join()
        .unwrap();
    println!("result: {r:?}");
}
