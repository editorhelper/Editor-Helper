//! Очередь задач: по одной загрузке и по одной установке за раз, строго в порядке запуска.
//! Загрузка следующей задачи идёт, пока ставится предыдущая; два установщика одновременно
//! не работают никогда — иначе они мешают друг другу (MSI, общие файлы Adobe).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::cancel::CancelFlag;

#[derive(Default)]
struct State {
    active: Option<String>,
    waiting: VecDeque<String>,
}

/// Один проход за раз; остальные ждут в порядке прихода.
#[derive(Default)]
pub struct Gate {
    state: Mutex<State>,
    changed: tokio::sync::Notify,
}

/// Право работать: освобождается при удалении.
pub struct Pass {
    gate: Arc<Gate>,
}

impl Drop for Pass {
    fn drop(&mut self) {
        self.gate.state.lock().unwrap().active = None;
        self.gate.changed.notify_waiters();
    }
}

impl Gate {
    /// Сколько задач впереди `id`: 0 — работает, None — задачи в очереди нет.
    pub fn ahead(&self, id: &str) -> Option<usize> {
        let s = self.state.lock().unwrap();
        if s.active.as_deref() == Some(id) {
            return Some(0);
        }
        s.waiting.iter().position(|w| w == id).map(|i| i + usize::from(s.active.is_some()))
    }

    /// Ждёт своей очереди. `waiting(n)` — впереди n задач (вызывается при изменении).
    /// None — отменено, место в очереди освобождено.
    pub async fn enter(self: &Arc<Self>, id: &str, cancel: &CancelFlag, waiting: &(dyn Fn(usize) + Send + Sync)) -> Option<Pass> {
        self.state.lock().unwrap().waiting.push_back(id.to_string());
        let mut told = None;
        loop {
            let notified = self.changed.notified();
            let ahead = {
                let mut s = self.state.lock().unwrap();
                if cancel.is_cancelled() {
                    s.waiting.retain(|w| w != id);
                    drop(s);
                    self.changed.notify_waiters();
                    return None;
                }
                if s.active.is_none() && s.waiting.front().is_some_and(|w| w == id) {
                    s.waiting.pop_front();
                    s.active = Some(id.to_string());
                    return Some(Pass { gate: self.clone() });
                }
                s.waiting.iter().position(|w| w == id).unwrap_or(0) + usize::from(s.active.is_some())
            };
            if told != Some(ahead) {
                told = Some(ahead);
                waiting(ahead);
            }
            // отмена — флаг без уведомления: проверяется по таймеру
            let _ = tokio::time::timeout(Duration::from_millis(150), notified).await;
        }
    }
}

/// Очереди менеджера установок.
#[derive(Default, Clone)]
pub struct Queue {
    pub downloads: Arc<Gate>,
    pub installs: Arc<Gate>,
}
