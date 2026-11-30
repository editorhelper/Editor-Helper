# Editor Helper: обзор проекта

> Это снимок архитектуры до реализации нового задания. Актуальные изменения поддержки, логов и Rust release workflows за 24–25.11.2026: [SUPPORT_LOGS_RELEASES.md](../SUPPORT_LOGS_RELEASES.md), [RELEASE_PROCESS.md](../RELEASE_PROCESS.md), [IMPLEMENTATION_VALIDATION.md](../IMPLEMENTATION_VALIDATION.md). В рамках следующего задания выполнена read-only проверка GitHub и части production metadata; её результаты в [RELEASE_CLEANUP_PLAN.md](../RELEASE_CLEANUP_PLAN.md).

Дата исследования: **2026-11-24**. База анализа — `2e979dc` от 2026-11-23, ветка `autonomous-improvements`. Это исследование исходников и безопасных локальных проверок. Состояние работающего VPS, Telegram-каналов, прав бота и опубликованных релизов в этой сессии независимо не проверялось.

## Назначение и фактическое состояние

Editor Helper — Windows-каталог программ, плагинов, скриптов и материалов для видеомонтажа: поиск, версии и сборки, скачивание, установка, обнаружение и удаление установленных компонентов. Доступ связан с Telegram. Владелец ведёт каталог через веб-админку и встроенную панель приложения, импортирует файлы из Telegram, управляет пользователями и обновлениями. Telegram-бот также обслуживает обращения поддержки.

Основная новая реализация — **Rust + Slint** на клиенте и **Rust + Axum** на сервере. Прежний **C#/.NET 8/WPF** клиент, ASP.NET Core сервер и WPF Setup сохранены. Это не полностью удалённая миграция: веб-админка физически находится в старой серверной директории, а tag-triggered release workflows всё ещё собирают C#-приложение. Поэтому выбирать компонент по названию корневой папки нельзя.

## Структура

| Путь | Содержание и точки входа |
|---|---|
| `rust/Cargo.toml`, `Cargo.lock` | Cargo workspace, зафиксированные зависимости, release profiles, patches UnRAR |
| `rust/crates/eh-app` | Slint GUI, `src/main.rs`, `src/app/mod.rs`, `ui/app.slint`; версия 0.6.0-beta.13 |
| `rust/crates/eh-client` | Каталог, сессии, настройки, установочный движок, detection, uninstall, updates/rollout |
| `rust/crates/eh-server` | `src/main.rs` → `lib.rs::build_state` → `app.rs::build_router`; API, бот, импорт, SQLite/JSON |
| `rust/crates/eh-setup` | Setup GUI, engine, uninstall, payload, утилита `eh-pack` |
| `rust/crates/eh-updater` | Независимый процесс обновления/отката, backup/restore и health check |
| `rust/crates/eh-shared` | SemVer, подписи релизов/политики, update jobs, package plans/recipes, PE/build metadata |
| `rust/crates/eh-cover` | Генерация растровых обложек и слоёв, шрифты/иконки |
| `rust/crates/eh-demo-installer` | Собственный тестовый EXE; не установщик неизвестного стороннего ПО |
| `rust/vendor/unrar`, `unrar_sys` | Vendored Rust/C++ UnRAR с локальными исправлениями callback томов и MinGW build |
| `rust/tools` | Стенды UI, rollback, compatibility, perf, release gate, packaging, emoji tools |
| `Editor Helper Client` | Legacy WPF: `App.xaml.cs`, `MainWindow.xaml.cs`, Services, Views; тестовый console runner |
| `Editor Helper Server/EditorHelper.Server` | Legacy ASP.NET Core, `Program.cs`, `ServerHost.cs`, Auth/Api/Storage/Telegram |
| `Editor Helper Server/EditorHelper.Server/wwwroot/index.html` | Общая SPA админки: HTML/CSS/обычный JavaScript, используется Rust-сервером |
| `Editor Helper Telegram Bot/TelegramBotService.cs` | Legacy бот, linked source C#-сервера, не обязательный отдельный процесс |
| `Setup` | Legacy WPF Setup/SFX, транзакционный InstallEngine, упаковка и тесты |
| `Shared`, `Tools/UpdateSigner` | Общие C# версии/подписи и CLI подписи |
| `.github`, `scripts` | CI Rust/.NET/Security/CodeQL, Dependabot, проверки ключей/JS, экспорт публичного снимка |
| `docs` | Существующие releasing/recovery/self-hosting/hardening; этот аудит — `project-analysis/` |
| `deploy` | Игнорируемые локальные артефакты; не является воспроизводимой tracked-конфигурацией production |

В HEAD 947 отслеживаемых файлов: 182 `.rs`, 138 `.cs`, 16 `.slint`, 10 `.xaml`; C++/headers главным образом относятся к UnRAR. Есть PowerShell, cmd, Python-инструменты и web JavaScript/CSS/HTML. Node не является серверным runtime приложения. WebView/Electron/Tauri не являются основой актуального Windows GUI.

## История разработки

Доступны 62 коммита во всех локальных ветках, начиная с baseline `87979c0` (2026-11-06). Истории до baseline здесь нет. Локально видны `main` и `autonomous-improvements`; удалённая история не запрашивалась.

| Период / коммит | Подтверждённое изменение |
|---|---|
| 06–07 ноября | WPF темы/локализация/поиск, ограничение фоновой анимации |
| `724c276`, 12 ноября | C# security fixes: SSRF, авторизация, версии |
| `86ed97d`, `1138b77`, 21 ноября | Накопленный C# код, затем большой Rust snapshot: клиент/сервер/установщик/обложки |
| 21–22 ноября | Detection, параметры установщиков, requirements, motion/lite mode, живые обложки, autoimport и версии |
| `fef0851`, 23 ноября | Реальное удаление и раздел «Установлено» |
| `a3378eb`, `99bc964` | Подписанная политика, глобальный rollback, отдельный updater и административный UI |
| `ec8268d`, `488562e`, `235d7aa` | Security CI/release gate, UI smoke, сверка версии updater и контракт additive DB |
| `31aa863` | Версия Rust 0.6.0-beta.13 |
| `10393a0`, `d20ef12` | Поддержка с тикетами и анимированные Custom Emoji; свежий support.db ещё не включён в старый recovery recipe |
| `2e979dc` | Журнал последних работ; сам журнал не является проверкой production в этой сессии |

Признаков отдельного отменённого Rust→WebView перехода не найдено. Изменения ролей и схем в identity migrations подтверждают предыдущие модели доступа. Дубли C#/Rust — сохранённые поколения системы, но они уже расходятся по функциям и контрактам.

## Объём и границы исследования

Прослежены точки входа, UI/state/callback цепочки, client services, install/uninstall и Windows helpers, API/middleware/auth, схемы и миграции, Telegram polling/support/emoji, MTProto/import, admin JS, подписи/setup/updater/rollback, tests, workflows и Git history. Сторонние generated `target/bin/obj/dist`, содержимое реальных БД и секретные значения не читались. У vendored UnRAR изучены существенные локальные изменения, не вся сторонняя C++ библиотека.

На старте `git status --short` показывал только `?? ava.jpg` и `?? ralph-test.txt`. Эти файлы не изменялись. Исходники не исправлялись, базы не мигрировались вручную, production не запускался и не обновлялся. Созданы только документы и корневой `AGENTS.md`; тесты создавали свои временные/генерируемые файлы.

## Навигация по результатам

- [ARCHITECTURE.md](ARCHITECTURE.md) — потоки и границы компонентов.
- [CLIENT.md](CLIENT.md), [PERFORMANCE.md](PERFORMANCE.md) — Windows GUI и стоимость рендеринга.
- [SERVER.md](SERVER.md), [TELEGRAM_BOT.md](TELEGRAM_BOT.md), [ADMIN_PANEL.md](ADMIN_PANEL.md) — серверные компоненты.
- [INSTALLATION_SYSTEM.md](INSTALLATION_SYSTEM.md), [UPDATE_AND_ROLLBACK.md](UPDATE_AND_ROLLBACK.md) — разные движки установки ПО и обновления самого приложения.
- [DATABASE.md](DATABASE.md), [SECURITY_AUDIT.md](SECURITY_AUDIT.md) — данные и безопасность.
- [TECHNICAL_DEBT.md](TECHNICAL_DEBT.md) — приоритеты и доказательства.
- [DEVELOPMENT_GUIDE.md](DEVELOPMENT_GUIDE.md) — сборка, безопасные тесты, результаты и ограничения.
