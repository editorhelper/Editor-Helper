//! Ожидание установки (перенос InstallerRunner.cs). Многие установщики распаковывают
//! себя, запускают дочерний процесс и сразу закрываются, поэтому ожидание идёт по всему
//! дереву процессов. Готовность всё равно решает проверка установки: если программа уже
//! найдена, а установщик закрыт, ждать оставшиеся процессы не нужно.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use crate::cancel::CancelFlag;
use crate::lang::t;
use crate::platform::process::{self, LaunchError};

pub const POLL: Duration = Duration::from_secs(1);

/// Запускает установщик и ждёт. `installed` вызывается на каждом шаге.
pub async fn run(
    installer: &Path,
    args: Option<&str>,
    installed: &(dyn Fn() -> bool + Sync),
    status: &(dyn Fn(&str) + Sync),
    cancel: &CancelFlag,
) -> Result<Option<i32>, LaunchError> {
    // Процессы, жившие до запуска, потомками установщика не считаются (защита от повторно выданных PID)
    let baseline: HashSet<u32> = process::snapshot().into_keys().collect();
    let root = process::start(installer, args)?;
    let texts = (
        t("Ожидание завершения установки", "Waiting for the installation to finish"),
        t("Ожидание завершения установки (работают дочерние процессы)", "Waiting for the installation to finish (child processes are running)"),
    );
    status(texts.0);
    Ok(wait_tree(root, baseline, installed, status, texts, cancel).await)
}

/// Деинсталлятор, записанный программой в Windows: тот же присмотр за деревом процессов
/// (NSIS копирует себя во временную папку и сразу закрывается). `removed` — программы уже нет.
pub async fn run_command(
    exe: &Path,
    params: &str,
    removed: &(dyn Fn() -> bool + Sync),
    status: &(dyn Fn(&str) + Sync),
    cancel: &CancelFlag,
) -> Result<Option<i32>, LaunchError> {
    let baseline: HashSet<u32> = process::snapshot().into_keys().collect();
    let root = process::start_command(exe, params)?;
    let texts = (
        t("Работает деинсталлятор программы", "The program's uninstaller is running"),
        t("Работает деинсталлятор программы (дочерние процессы)", "The program's uninstaller is running (child processes)"),
    );
    status(texts.0);
    Ok(wait_tree(root, baseline, removed, status, texts, cancel).await)
}

/// Ожидание дерева процессов: пока жив запущенный процесс или его потомки; раньше —
/// если цель (`done`) уже достигнута, а сам процесс закрылся.
async fn wait_tree(
    root: process::Launched,
    baseline: HashSet<u32>,
    done: &(dyn Fn() -> bool + Sync),
    status: &(dyn Fn(&str) + Sync),
    texts: (&str, &str),
    cancel: &CancelFlag,
) -> Option<i32> {
    let mut tracked: HashSet<u32> = HashSet::from([root.pid]);
    loop {
        if cancel.is_cancelled() {
            return root.exit_code();
        }
        let snap = process::snapshot();
        loop {
            let mut grew = false;
            for (pid, parent) in &snap {
                if !tracked.contains(pid) && tracked.contains(parent) && !baseline.contains(pid) {
                    tracked.insert(*pid);
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
        let alive: Vec<u32> = tracked.iter().filter(|p| snap.contains_key(p)).copied().collect();
        let root_alive = alive.contains(&root.pid) && root.exit_code().is_none();
        if !root_alive && done() {
            return root.exit_code();
        }
        if alive.is_empty() || (alive.len() == 1 && !root_alive && alive[0] == root.pid) {
            return root.exit_code();
        }
        status(if root_alive { texts.0 } else { texts.1 });
        tokio::time::sleep(POLL).await;
    }
}
