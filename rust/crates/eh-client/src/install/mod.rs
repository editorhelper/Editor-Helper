//! Установка программ из постов Telegram: скачивание, распаковка, запуск, проверка.

pub mod cache;
pub mod copier;
pub mod detector;
pub mod downloader;
pub mod extractor;
pub mod hash;
pub mod ledger;
pub mod installer;
pub mod locator;
pub mod manager;
pub mod manual_uninstall;
pub mod program_detection;
pub mod queue;
pub mod related_data;
pub mod runner;
pub mod uninstaller;
pub mod worker;
