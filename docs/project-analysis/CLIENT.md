# Windows-клиент Editor Helper

Срез исходников: `2e979dc`, исследование 24.11.2026. Этот документ основан на коде, а не на предположении о завершённой миграции. После анализа выполнен короткий запуск копии Slint-приложения с временным профилем и синтетическим локальным каталогом: получены и просмотрены четыре самоснимка home/all/detail/settings. Production и настоящие сторонние установщики не запускались; результаты тестов и границы UI smoke см. в `DEVELOPMENT_GUIDE.md` и `PERFORMANCE.md`.

## Реальный стек и границы миграции

Основной новый клиент — `rust/crates/eh-app` (Rust, Slint 1.19, winit, femtovg/OpenGL по умолчанию); библиотека операций — `rust/crates/eh-client`. Версия `eh-app/Cargo.toml` — `0.6.0-beta.13`. Это нативный интерфейс Slint: React, TypeScript и WebView для основного окна не используются. JS/HTML административной страницы относится к серверной веб-админке.

Полноценный прежний клиент остаётся в `Editor Helper Client/`: C#, .NET 8, WPF, XAML, SharpCompress, DPAPI. `EditorHelper.csproj` по-прежнему собираем; его собственное поле Version (`0.0.2-beta`) нельзя считать версией установленного production-клиента. Фактическое назначение релизов определяется release-скриптами и метаданными дистрибутивов.

## Запуск и потоки

`eh-app/src/main.rs::main` сначала проверяет специальные режимы того же EXE:

| Аргумент | Исполнитель |
|---|---|
| `--eh-extract-worker` | `eh-client/src/install/worker.rs::worker_main`, RAR в главном потоке отдельного процесса |
| `--eh-copy-worker <job>` | `install/copier.rs::run_copy_worker`, копирование через UAC |
| `--eh-delete-worker <job>` | `install/uninstaller.rs::run_delete_worker`, удаление через UAC |

Обычный запуск: panic hook → именованный session mutex `Local\EditorHelper.Rust.SingleInstance` → выбор backend winit → `rollout::mark_started` → Tokio runtime с четырьмя worker threads → `MainWindow::new` → `App::start` → Slint event loop. Через 8 секунд работы окна отмечается `rollout::mark_healthy`; это проверка жизнеспособности окна, а не полноты всех функций.

`eh-app/src/app/mod.rs::App` хранит UI-состояние в `Rc`, `Cell`, `RefCell` на потоке интерфейса. Сеть и длительные операции отправляются в Tokio; `app::post` возвращает результат через `slint::invoke_from_event_loop`. Тяжёлая генерация слоёв обложек и сканирование установленного выполняются через `spawn_blocking`.

## Навигация и каталог

`ui/app.slint` — главное окно и оверлеи; `ui/types.slint` — контракты моделей, `ui/theme.slint` — палитра и Motion. Контроллеры разделены по файлам в `src/app/`:

| Модуль | Ответственность |
|---|---|
| `pages.rs` | Home, All, Scripts, Plugins, Programs, Library, Downloads, переключение страниц и поиск |
| `cards.rs` | `CardData`, метки установки, версии, загрузка обложек |
| `detail.rs` | страница программы, выбор версии/репака, установка, зависимости, диалоги |
| `installed.rs` | раздел установленных версий, фоновая проверка, обновление строк |
| `uninstall.rs` | единая UI-точка удаления и быстрые действия карточек |
| `account.rs` | Telegram-вход, аккаунты, видимость админки |
| `admin.rs`, `admin_auto.rs` | встроенные административные экраны и автоимпорт |
| `settings.rs` | настройки и пользовательский сценарий обновления |
| `cover_art.rs` | сцены автоматически сгенерированных обложек |

`pages.rs::load_page` закрывает прежние detail/editor/menu, увеличивает `content_version` и `page_serial`, сбрасывает поиск/прокрутку. `with_catalog` отбрасывает устаревший сетевой ответ после перехода на другую страницу. Поиск локальный по уже загруженному набору (`eh-client/src/search.rs`), с debounce 140 мс; выдача добавляется порциями `CHUNK = 30`. Это ограничение числа показанных карточек, а не серверная пагинация всего каталога.

`eh-client/src/catalog.rs` содержит `RemoteCatalog`, `LocalCatalog` и enum `Catalog`. Remote использует `/api/v1/catalog`, `/api/v1/resources/{id}`, память с TTL 60 секунд и дисковую офлайн-копию `catalog-cache-<sha256(base)[..12]>.json`. Офлайн-копия разрешена при сетевом сбое/5xx (TTL 15 секунд); 401/403 не превращаются в офлайн-успех. Локальный каталог — `Data/Catalog/catalog.json` рядом с EXE. Настройки Rust по умолчанию выбирают remote, legacy `.csproj` генерирует defaults с local; при сравнении версий это различие существенно.

## Карточки и обложки

`ui/card.slint::ResourceCard` открывает страницу по клику на тело; скачивание запускается отдельным явным quick action. Метки «установлено» вычисляются через общий detection, а не только по истории скачивания. Несколько `ResourcePackage` объединяются карточкой, `for_package` создаёт вариант конкретной версии; подписи версий/репаков формирует `card_versions.rs`.

`cards.rs::cover_for` использует локальный файл или асинхронно получает удалённую обложку. `eh-cover::looks_generated` отличает сгенерированный JPEG: для известных программ клиент строит собственную многослойную сцену через `cover_art.rs::art_for`/`eh-cover::render_layers`. Изображение владельца отображается как исходный растр. `CoverArt` содержит flat-изображение и отдельные слои; используется и в каталоге, и на странице программы. Подробный анализ движения и стоимости — в `PERFORMANCE.md`.

## Установки, загрузки и библиотека

`App::create_installs` собирает `InstallContext`: HTTP-downloader, `RealSystem`, `ProgramDetection`, ledger и UI callbacks. `InstallManager` живёт независимо от страницы; смена вкладки/сворачивание не прекращает операцию. Он публикует `JobEvent::{Changed,NeedsUser,Finished}`. У одной версии разрешена одна активная задача; общая очередь с лимитом параллелизма отсутствует.

Есть два действующих пути:

1. Пакет из Telegram/каталога — `install/installer.rs::install`, общий движок Installer/Portable/Copy/Manual, подробно в `INSTALLATION_SYSTEM.md`.
2. Обычный ресурс с `download_url` — `file_download.rs::download`; затем legacy-compatible `installation.rs::install_resource` копирует отдельный скрипт либо показывает ручную инструкцию. Этот второй путь реально вызывается из `detail.rs::detail_secondary_checked`; комментарий «никогда не запускает EXE» в `installation.rs` описывает только его, а не все приложение.

`installed.rs::scan_installed` проверяет все пакеты каталога в фоне. В разделе видны и вручную установленные программы, если их распознают правила. Это не полный список всех приложений Windows. `Favorites` может храниться на сервере; `DownloadsIndex` хранит локальные пути скачанного. Наличие записи скачивания не доказывает установку.

## Авторизация и настройки

`account.rs` показывает Telegram-overlay и опрашивает challenge примерно раз в 2 секунды. Сетевой протокол реализует `eh-client/src/session.rs::SessionService`: challenge/status/complete, restore, sign out, owner account switching. `SessionUser` содержит системную роль, beta flag и custom roles; custom roles меняют отображение, но не полномочия. Встроенная админка видна Owner при remote-каталоге (`apply_admin_access`); реальная защита должна оставаться на сервере.

`session.rs::same_origin` и `authorize` ограничивают отправку Bearer исходным сервером; внешняя ссылка скачивания не должна получать его токен. HTTPS обязателен для удалённого сервера, HTTP разрешён только loopback. Секреты на Windows защищает DPAPI: `session.bin`, `accounts.bin`, `device.key`; это не JWT-декодирование на UI. Сведения о серверной валидации — в `SERVER.md`.

Поддержка из settings: `eh-client/src/support.rs::SupportInfo` собирает версию приложения/Windows, update channel, раздел и последнюю реальную crash entry (до 600 символов); `preview` показывает ровно отправляемые сведения. Пути профиля/токеноподобные значения очищает `crash_log::sanitize`, сервер повторяет очистку. `SessionService::support_link(Some(...))` отправляет diagnostics только авторизованному API, без вложения запрашивает обычный link; `is_support_link` принимает только проверенную `https://t.me/<bot>?start=...`. Это deep link в серверный Telegram support, не отдельная локальная ticket-база.

`paths.rs::user_data` по умолчанию `%LOCALAPPDATA%\EditorHelper`, а `EDITORHELPER_USER_DATA` задаёт изолированную папку теста. Там лежат `settings.json`, favorites/downloads, detection/ledger, updates/installs, сессия. `migrate_legacy_state` копирует переносимые данные без перезаписи уже существующих. Формат настроек PascalCase совместим с C#; `safe_file` использует атомарную запись/резервную копию. Некоторые вызывающие функции игнорируют ошибки сохранения: успешное изменение UI не всегда означает успешную запись на диск.

## Ошибки и уведомления

Каталог имеет отдельные состояния loading/error/empty, установка — этапы Failed/Cancelled/Unconfirmed/Manual. `crash_log.rs` устанавливает panic hook и пишет диагностический файл; он не превращает произвольный panic фоновой задачи в корректное завершение `InstallManager`. `App::toast` ведёт одну модель уведомлений, максимум три видимых, уход через 420 мс.

`src/tray.rs` использует Win32 `Shell_NotifyIconW` и `ITaskbarList3`: системные уведомления, возврат окна по клику, прогресс панели задач, восстановление значка после перезапуска Explorer. Это Win32 notification area/balloon API, а не собственная веб-нотификация. Сценарии уведомления/сворачивания зависят от Windows и не подтверждаются библиотечными unit-тестами.

## Legacy WPF

`Editor Helper Client/App.xaml.cs::OnStartup` применяет язык/настройки, регистрирует CrashLog handlers и частоту анимации. `MainWindow.xaml` + `MainWindow*.cs` управляют навигацией/установками/обновлениями; `Views/ResourceDetailView*`, `Ui/ResourceCardView.cs` реализуют карточки и детали. `Ui/Motion.cs`, `SpaceBackground.cs`, `ThumbnailLoader.cs`, `TrayNotifier.cs` — прежние реализации движения/обложек/уведомлений. `Services/Install/PackageInstaller.cs` — прежний package pipeline; `Services/InstallationService.cs` — отдельные ресурсы. Он не обладает автоматически всеми новыми возможностями Rust (ledger-удаление, новые рецепты и rollout нельзя переносить по аналогии).

## Подтверждённые ограничения и что проверять при изменениях

- Реальная двойная реализация C#/Rust и два пути установки требуют явного выбора затрагиваемого runtime; нельзя считать C# удалённым.
- `InstallManager` запускает разные ресурсы параллельно; `App` имеет только один `confirm` и один `menu` handler. Новый вопрос заменяет предыдущий, его oneshot sender уничтожается: первый сценарий может получить отказ/отмену. Сериализации диалогов нет.
- `NeedsUser` обёрнут вокруг choose_installer/confirm_launch, но не вокруг всех choose_folder/choose_option/confirm_copy; сигнал трея «нужно решение» покрывает не каждый вопрос.
- `request_install` проверяет зависимости на уровне UI; прямой библиотечный вызов `install` не выполняет ту же полную таблицу preflight редакторов. Внешний новый entry point должен вызывать подходящую проверку.
- `ui-script` и `src/uiscript.rs`, `snapshot.rs`, `tools/demo/*` предоставляют сценарные проверки, но библиотечные тесты не доказывают фактическую плавность на встроенной графике или правильность UAC/реальных uninstallers.
