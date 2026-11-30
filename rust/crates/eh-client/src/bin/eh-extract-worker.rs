//! Отдельный исполнитель распаковки для тестов (в приложении ту же роль играет сам
//! EditorHelper.exe с флагом `--eh-extract-worker`).

fn main() {
    let code = if std::env::args().nth(1).as_deref() == Some(eh_client::install::worker::WORKER_FLAG) {
        eh_client::install::worker::worker_main()
    } else {
        eprintln!("Использование: eh-extract-worker {}", eh_client::install::worker::WORKER_FLAG);
        2
    };
    std::process::exit(code);
}
