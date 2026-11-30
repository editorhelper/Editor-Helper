# Linux-сервер Editor Helper

Проверено по рабочему дереву `2e979dc` от 2026-11-23, анализ 2026-11-24. Исходники и тестовые сценарии прочитаны; действующий VPS, его конфигурация и базы не опрашивались. Поэтому «реализовано» ниже означает наличие рабочего пути в коде, а не независимое подтверждение текущего production deployment. Результаты запуска тестов см. в `DEVELOPMENT_GUIDE.md`.

## Реальный стек и две реализации

- Основной сервер: `rust/crates/eh-server`, Rust 2021, Axum 0.8, Tokio, reqwest/rustls, bundled SQLite через rusqlite 0.43, grammers 0.12 для Telegram MTProto. Бинарник `editor-helper-server`, точка входа `src/main.rs::main`.
- Сохранён прежний сервер: `Editor Helper Server/EditorHelper.Server`, ASP.NET Core Minimal API, .NET 8, Microsoft.Data.Sqlite, WTelegramClient. `Program.cs` → `ServerHost.Create`. Он нужен для совместимости и аварийного возврата; его функциональность уже отличается от Rust.
- Веб-админка общая: `Editor Helper Server/EditorHelper.Server/wwwroot/index.html`; Rust загружает её через `api/admin_page.rs`, а при сборке/деплое она должна быть доступна как ресурс. Не следует считать старую директорию C# неиспользуемой целиком.
- Telegram-бот — фоновая задача того же сервера, отдельного обязательного bot daemon нет. C#-бот находится в отдельной директории, но подключён в серверный `.csproj` как linked source.

## Запуск и связи

`main` инициализирует tracing, читает `ServerConfig::load`, отклоняет опасные режимы через `security_problems`, ограничивает Unix-права папки данных, вызывает `build_state`, seeder и запускает фоновые процессы. `lib.rs::build_state` открывает identity/support SQLite, JSON-каталог, источники файлов, MTProto, rollout и autoimport. `app.rs::build_router` объединяет маршруты и middleware, затем Axum слушает TCP.

В production TLS ожидается на reverse proxy; сам сервер слушает HTTP, по умолчанию `127.0.0.1:5080`. `EDITORHELPER_PUBLIC_URL` задаёт внешний URL. `EDITORHELPER_BEHIND_PROXY` разрешает использование заголовков forwarded. Фактический peer IP при этом не сверяется со списком доверенных proxy: proxy обязан переписывать `X-Forwarded-For`, origin должен оставаться недоступным извне.

Состояние процесса: `app.rs::AppState` содержит `Arc` на `IdentityStore`, `CatalogRepository`, `FileSourceResolver`, `BotApi`, `PostStore`, `AutoImport`, `Rollout`, `SupportStore`; кеш релизов и rate limiter находятся в памяти.

## Middleware и контракты

Порядок обработки: forwarded → security headers → ограничение сети админки → размер тела → rate limiting → routes. Заголовки: nosniff, no-referrer, DENY, COOP/CORP, Permissions-Policy, CSP, HSTS при HTTPS; чувствительные endpoints получают no-store. Страница админки имеет собственную CSP с nonce.

`ADMIN_ALLOWED_IPS` действует на `/admin` и `/admin/*`, включая административный API. При отказе возвращается 404. Пустой список сетей означает отсутствие сетевого ограничения, но не отключает проверку Owner.

`body_limit_for`: JSON 256 KiB, баннер 5 MiB, файл 100 MiB, Telegram upload 50 MiB плюс multipart overhead. Auth completion/start/logout ограничиваются отдельно; для Owner/updates есть ведро по IP и дополнительное по bearer. Bulk download/banner намеренно исключены из rate limiter, лимита числа одновременных потоков в этом middleware нет.

`json_response`, `message`, `internal` формируют HTTP-ошибки. `internal` пишет подробность через tracing, наружу отдаёт общий текст. В ряде ошибок источников возвращается текст внешней ошибки, поэтому его очистка остаётся важной. `json_ci.rs` обеспечивает case-insensitive чтение и совместимую PascalCase-запись серверных JSON; HTTP DTO обычно camelCase. Это осознанная совместимость с C#, а не единый автоматически выведенный контракт.

## Карта маршрутов

| Область | Основные маршруты | Проверка |
|---|---|---|
| Каталог | `GET /api/v1/catalog`, `/resources`, `/resources/{id}`, `/banner`, `/health` | Каталог/обложки публичны, выдаются published |
| Файлы | `/resources/{id}/download`, `/files/{index}`, `/packages/{package_id}/files/{index}` | Действительная сессия; unpublished/pending закрыты |
| Вход | `/auth/telegram/start`, `/status/{request_id}`, `/complete`, `/cancel`, `/session`, `/logout` | Challenge + device hash, затем bearer |
| Тестовый вход | `/auth/dev/*` | Development и разрешающий флаг; production startup guard |
| Избранное | `/api/v1/me/favorites`, `/{resource_id}` | Сессия; ключ `(user_id, resource_id)` |
| Обновления | `/api/v1/updates/check`, `/download`, `/policy`, `/report` | Сессия; beta permission; подписанная политика |
| Поддержка | `/api/v1/support/link`, `/diagnostics` | link публичен, diagnostics требует сессию |
| CRUD и публикация | `/admin/api/resources`, `/{id}`, `/duplicate`, `/publish`, `/unpublish`, `/hide`, `/banner`, `/trash` | `require_owner` |
| Пользователи и аудит | `/admin/api/users`, `/{id}/role`, `/beta`, `/block`, `/audit` | Owner, audit проверяет роль отдельно |
| Импорт и файлы | `/admin/api/telegram/*`, `/files/*`, `/sources/hash`, `/autoimport/*`, `/installer-meta`, `/generate-cover` | `require_owner` |
| Управление релизами | `/admin/api/updates/{channel}/pause`, `/block`, `/stable`, `/rollback/*` | Owner; дополнительные подтверждения rollout |

Маршруты объявлены в `auth/endpoints.rs`, `api/{public,packages,admin,import,autoimport,covers,installer_meta,updates,rollout,support}.rs`. Развёрнутую карту админки и обновлений см. в соответствующих документах.

## Авторизация, сессии и роли

JWT не используется. `IdentityStore::create_session` выдаёт 32 случайных байта OsRng в base64; база хранит SHA-256, даты и отзыв. User-сессия живёт 12 часов, Owner — по умолчанию 4, конфиг допускает 1–24. `authenticate` каждый раз читает пользователя, блокировку и актуальные роли; блокировка отзывает все сессии. Смена ролей поэтому не требует ожидания истечения старого bearer.

Текущие системные роли — User и Owner. VIP сохранён для совместимости схемы и при открытии превращается в User; beta — отдельный `is_beta_tester`. `ensure_configured_owner` делает Owner только Telegram ID из конфигурации и понижает посторонних Owner. Он запускается в фоне при старте, и его ошибку логируют. `custom_roles`/`user_roles` и `has_permission` используются прежде всего командами Telegram; административный HTTP CRUD по-прежнему требует системного Owner. Права поддержки admin/agent — ещё одна отдельная модель в support.db.

`require_owner` доверяет только серверной сессии с Owner. Статичный `X-Admin-Token` допускается лишь в Development с флагом, сравнивается constant-time. После изменяющих запросов пишется общий audit; некоторые операции пишут дополнительный предметный audit. Ошибка записи общего audit игнорируется, outcome HTTP-запроса в нём не сохранён.

Вход начинается с device ID 16–128 ASCII-символов, сохраняется его хеш и request ID с TTL 5 минут. Telegram подтверждает challenge; для первой привязки привилегированного аккаунта требуется выбрать число из приложения. Завершение сверяет исходное устройство, одноразовость, актуальную привязку и блокировку в транзакции. Подписка проверяется ботом и повторно `telegram_complete`; сетевой сбой закрывает вход. При отсутствии настроенного канала подписка не требуется. После выдачи bearer подписка при каждом скачивании заново не проверяется: выход из канала не отзывает существующую сессию немедленно.

## Источники и фоновая работа

`sources/mod.rs::FileSourceResolver`: local под `data/files`, внешний HTTP(S), Telegram Bot API. HTTP-редиректы обрабатываются вручную, каждый следующий URL проверяется. Отдача streaming, локальный буфер 64 KiB. Старый Bot API source ограничен 20 MiB; большие packages идут через `telegram/mtproto.rs::MtprotoPostStore` от имени бота, с `TELEGRAM_API_ID/HASH`. MTProto-сессия Rust — `MemorySession`, вход при старте/первом обращении; комментарии старой документации о `mtproto.session` относятся не ко всему текущему Rust-пути. Блоки файлов 512 KiB, prefetch 2, поддержаны Range и возобновление. `X-Accel-Buffering: no` предотвращает буферизацию больших packages nginx на диск.

Фоновые процессы:

1. `api/scheduled.rs::spawn` каждые 30 секунд публикует scheduled cards через те же проверки, что кнопка владельца; сохраняет `schedule_error` при отказе.
2. `telegram/bot.rs::BotService::run` читает getUpdates последовательно, подтверждает вход, обслуживает меню, поддержку и channel discovery.
3. `autoimport::spawn` запускает scan/analyze и отдельную полную verify-загрузку. Источником является явный `TELEGRAM_FILES_CHANNEL_ID` либо канал большинства имеющихся packages. Прогресс в `autoimport.json`; повтор после временных ошибок с ограничением попыток. Новые карточки draft, версии pending. Публикация не происходит автоматически.
4. Bot support housekeeping каждые 5 минут создаёт пропущенные темы, повторяет пользовательские сообщения, напоминает сотрудникам и очищает старые данные.

Autoimport читает заголовки архивов и метаданные EXE, не запускает установщики. Полная verification потоково считает SHA-256; некоторые CRC сжатого/зашифрованного RAR проверить без распаковки нельзя, это отмечается в результате. В ZIP-проверке есть ограничение раскрытия по заявленному размеру, но оно не заменяет общий ресурсный бюджет.

## Хранение и развёртывание

`EDITORHELPER_DATA_DIR` должен быть стабильной явной директорией вне бинарника. `resolve_data_dir` умеет искать существующую базу выше build directory и копировать прежние данные в профиль; это удобство не заменяет deployment contract. `catalog.migrate()` и `ensure_package_ids()` выполняются при построении состояния, поэтому даже диагностический запуск с реальной папкой данных может записывать JSON. Для анализа/тестов обязательна временная копия.

`docs/SELF_HOSTING.md`, `docs/HARDENING.md`, `docs/RECOVERY.md` описывают Linux/systemd, nginx/TLS, непривилегированного service user и read-only application directory. Готовая production-конфигурация в игнорируемом `deploy/` не включалась в отчёт и не исполнялась. Автоматический orchestration/migration service в исходниках не обнаружен. C# fallback и Rust не следует одновременно запускать с одной data directory и одним bot token.

## Подтверждённые ограничения и риски

- SSRF DNS TOCTOU: `validate_resolved` разрешает DNS для проверки, а reqwest делает отдельное разрешение при соединении; проверенный адрес не закреплён. Тест `dns_rebinding_is_caught` проверяет localhost/несуществующий домен, а не настоящую смену DNS.
- Local path confinement лексический: `resolve_local` нормализует путь, но не canonicalize конечный файл; symlink внутри files может вести наружу. Это требует возможности создать такую ссылку на сервере, удалённая эксплуатация данным исследованием не доказана.
- Нет атомарной транзакции между JSON-каталогом, autoimport и SQLite. Есть отдельные замки и атомарная замена файла, но read→await→upsert карточки может перезаписать параллельное изменение другого процесса/операции. Межпроцессных lock для JSON нет.
- Bulk потоки не ограничены по числу и не проходят request rate limiter. Это потенциальный риск стоимости/нагрузки, production нагрузочный тест не проводился.
- Некоторые SupportStore-запросы вызываются синхронно прямо из async bot handlers; busy_timeout 30 секунд может блокировать Tokio worker при конкуренции. IdentityStore использует spawn_blocking, что лучше изолирует сеть.
- Бот и housekeeping запускаются detached `tokio::spawn`, supervisor перезапуска отдельной упавшей задачи не обнаружен. Обычные сетевые ошибки имеют retries; panic — другая категория.

## Проверки и границы покрытия

`tests/api.rs` поднимает настоящий локальный Axum с fake Telegram/GitHub/PostStore: вход, owner/device challenge, CRUD, publish, Range, beta, лимиты, сети, rollout и redteam. `tests/autoimport.rs` использует собственный канал и archive fixtures; проверяет повторы, рестарт, тома, контрольные суммы, preservation manual edits. `tests/support.rs` проверяет двусторонние сообщения, роли, поддельные callback, restart/idempotency, диагностические ссылки и emoji fallback.

`older_server_accepts_newer_additive_schema` добавляет будущие столбцы в тестовую БД и повторно открывает её текущим сервером. Это полезный контракт, но не запуск произвольного старого бинарника. Отдельный `rust/tools/compat/compat.ps1` проверяет C#↔Rust контракт. C# suite — консольный runner (`dotnet run`), имеет opt-in real Telegram branch через `EH_REAL_TG`; переменную нельзя случайно наследовать при безопасном запуске тестов.
