fn main() {
    let fx = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../Editor Helper Client/tests/EditorHelper.Tests/Fixtures/Packages");
    let out = std::env::temp_dir().join("eh-rar-probe");
    let _ = std::fs::remove_dir_all(&out);
    let set = eh_shared::package_plan::plan(&["Single.rar"], "auto", None).archives[0].clone();
    let r = eh_client::install::extractor::extract(&set, &fx, &out, 0, 1, &|_| {}, &eh_client::cancel::CancelFlag::default());
    println!("{r:?}");
    fn walk(d: &std::path::Path, depth: usize) {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            println!("{}{} {}", " ".repeat(depth * 2), p.file_name().unwrap().to_string_lossy(), std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0));
            if p.is_dir() {
                walk(&p, depth + 1);
            }
        }
    }
    walk(&out, 0);
}
