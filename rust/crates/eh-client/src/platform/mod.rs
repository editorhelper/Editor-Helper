//! Обёртки над Windows API. Небезопасный код живёт только здесь, каждый вызов
//! снабжён объяснением, почему он корректен.

pub mod disk;
pub mod dpapi;
pub mod known_folders;
pub mod process;
pub mod registry;
pub mod signature;
