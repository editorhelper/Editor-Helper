//! Сколько занимают системные проверки установки (реестр, папки) без кэша и с кэшем.
use eh_client::install::detector::{RealSystem, SystemProbe};
use std::time::Instant;

fn main() {
    let sys = RealSystem::default();
    for round in 0..3 {
        sys.invalidate();
        let t = Instant::now();
        let n = sys.uninstall_entries().len();
        let a = t.elapsed();
        let t = Instant::now();
        let d = sys.uninstall_details().len();
        let b = t.elapsed();
        let t = Instant::now();
        let f = sys.program_folders().len();
        let c = t.elapsed();
        let t = Instant::now();
        let _ = sys.uninstall_entries().len();
        let cached = t.elapsed();
        println!("круг {round}: записи {n} за {a:?}; подробно {d} за {b:?}; папки {f} за {c:?}; из кэша {cached:?}");
    }
}
