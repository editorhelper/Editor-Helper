# Архитектура и реальные связи

Исследовано 2026-11-24, HEAD `2e979dc`. Пути ниже относительно корня репозитория. Развёртывание на VPS описано исходниками/runbooks; его актуальное состояние не проверялось.

## Основная система

```mermaid
flowchart TD
    UI[Windows: eh-app / Slint] --> CL[eh-client: services и install manager]
    CL -->|HTTPS /api/v1| PROXY[nginx / TLS на VPS]
    WEB[Браузер: общий index.html] -->|Bearer /admin/api| PROXY
    UI -->|Native admin /admin/api| PROXY
    PROXY --> API[eh-server / Axum / Tokio]
    API --> ID[(identity.db: users / sessions / roles / audit)]
    API --> SUP[(support.db: tickets / messages / staff)]
    API --> JSON[catalog.json / discovered.json / autoimport.json]
    API --> POLICY[update-policy.json + отдельный ключ политики]
    API --> FILES[Локальные files / covers / trash]
    API --> BOT[BotService в том же процессе]
    BOT -->|Bot API long polling| TG[Telegram]
    API --> MT[MTProto PostStore / grammers]
    MT --> TG
    API --> HTTP[Внешние HTTP источники с SSRF проверкой]
    API --> GH[GitHub releases: stable / private beta]
    CL --> DATA[LOCALAPPDATA / EditorHelper: JSON + DPAPI]
    CL --> INST[Install engine: download / extract / locate / run or copy]
    INST --> WIN[Windows EXE / MSI / registry / Adobe host folders]
    WIN --> DET[Detection + installed ledger]
    DET --> UI
    CL --> UPD[Отдельный eh-updater]
    UPD --> SETUP[Подписанный eh-setup distribution]
    SETUP --> APPDIR[Папка бинарников приложения]
    UPD -->|health failure| BACKUP[Возврат backup]
```

SQLite не содержит весь каталог. Telegram-бот не отдельный обязательный сервис, Cloudflare SDK/Worker/Pages/R2/D1/wrangler в архитектуре не обнаружены. Импорт из «облака» в коде означает прежде всего Telegram и внешние URL, а не универсальный cloud control plane.

## Карта ответственности

| Компонент | Основной код | Ответственность |
|---|---|---|
| GUI composition | `eh-app/src/main.rs`, `app/mod.rs`, `ui/app.slint` | Жизненный цикл, state, страницы, Tokio↔Slint dispatch |
| Карточки | `eh-app/src/app/{cards,detail,pages,cover_art}.rs`, `ui/{card,cover,catalog,detail}.slint` | Модели карточек, версии, actions, обложки и анимация |
| Session | `eh-client/src/{session,device}.rs`, `platform/dpapi.rs` | Device challenge, bearer, DPAPI, несколько аккаунтов |
| Server auth | `eh-server/src/auth/{endpoints,identity,login,models}.rs` | One-time challenge, Telegram identity, subscription, роли и отзыв |
| API composition | `eh-server/src/{main,lib,app,config}.rs` | DI через Arc state, middleware, startup guards |
| Catalog | `eh-client/src/{catalog,card_versions,search,model}.rs`, `eh-server/src/storage/{model,repository,store}.rs` | Remote/offline representation, filtering, card/package identities, JSON persistence |
| Admin | `eh-server/src/api/{admin,import,autoimport,rollout}.rs`, общий `wwwroot/index.html`, `eh-app/src/app/admin*.rs` | Owner CRUD/users/publish/import/update policy |
| Import | `eh-server/src/telegram/{posts,mtproto}.rs`, `autoimport/*`, `api/packages.rs` | Read posts, group multipart, inspect metadata, full download verify, drafts/pending |
| Bot/support | `eh-server/src/telegram/{bot,bot_api,theme}.rs`, `telegram/support/*` | Вход, подписка, меню, tickets/staff/retries, Custom Emoji |
| Third-party installs | `eh-client/src/install/*`, `requirements.rs`, `eh-shared/src/{package_plan,install_recipe}.rs` | Общий pipeline и recipes; Windows execution/copy/detection/uninstall |
| Application distribution | `eh-setup/src/{main,engine,payload,embedded,uninstall}.rs` | Транзакционная установка самого Editor Helper, manifest/registration |
| Updates | `eh-client/src/{updates,rollout}.rs`, `eh-updater/src/*`, `eh-shared/src/update_*.rs` | ECDSA release verification, policy, job, recovery/health |
| Release tools | `rust/tools/setup/make-dist.ps1`, `rust/tools/release-gate.ps1` | Rust release preparation; не путать с C# tag workflows |

Названия `eh-*` в таблице сокращают `rust/crates/eh-*`.

## Основные последовательности

### Вход

Клиент создаёт/читает device secret → `/auth/telegram/start` → бот получает deep link challenge → проверяет приватный chat, пользователя/роль/подписку и при необходимости number match → клиент опрашивает status → `/complete` повторно проверяет подписку и связывает устройство в SQLite transaction → выдаётся opaque bearer. В Windows он шифруется DPAPI, в серверной БД остаётся SHA-256. JWT/cookie session в этом пути нет. Подробности и сроки — `SERVER.md`.

### Каталог, автоимпорт и установка

Channel discovery / scan → `autoimport/{group,archive,analyze,profiles,cards,verify}.rs` → анализ без запуска EXE → draft карточка/новый pending package → полная download verification и SHA metadata → проверка владельцем → publish → публичный каталог. Скачивание bytes требует сессию. Большие файлы идут streaming MTProto→API→клиент, не через Bot API getFile целиком.

На клиенте выбор версии/сборки → requirements/detection → InstallManager → план пакета → download/resume → optional SHA → extraction worker → installer locator/подтверждение подписи → внешний installer либо portable/plugin copy → detection/ledger → обновление карточек и Installed Library. Последнее действие не означает атомарную транзакцию всего стороннего installer: его поведение вне контроля приложения.

Удаление использует ledger файлов для copy/portable либо Windows uninstall entry для программ с установщиком. Неизвестные внешние установки без безопасного uninstall plan показываются как недоступные для удаления. Удаление самого Editor Helper — другой engine в `eh-setup`.

### Обновление и глобальный rollback

GitHub release metadata → серверный check с beta permission и rollout limits → клиент проверяет EHPOL1 policy → загрузка `.exe`, `.sha256`, `.sig` → ECDSA release verification → локальный update job → копия независимого updater вне application folder → повторная проверка подписей/пути/версии → backup → setup distribution → запуск → health/version validation → success либо restore → отчёт в administrative statistics.

Rollback — команда на конкретный ранее подписанный release, затрагивающая явный список версий. Отдельный policy key не позволяет подписать произвольный installer. Есть floor и anti-replay. Старый C# клиент этого policy protocol не имеет; server rollback не является частью client rollback.

## Совместимость и опасные границы

- C#/Rust используют общие API/форматы и user-data folder, но они не feature-identical. Нативный Rust администратор имеет autoimport UI, общий web UI охватывает другой набор действий.
- Верхний Cargo workspace version 0.1.0 не равен продуктовой версии: app/setup/updater имеют собственные 0.6.0-beta.13. Не определять клиентскую версию по версии eh-server crate.
- JSON read/write и SQLite transaction — разные гарантии. Единой транзакции между файлами и двумя SQLite нет.
- В production нужен один сервер/poller на token/data root. Одновременный C# fallback и Rust создают конкуренцию polling и JSON writes.
- Роль Owner, beta entitlement, custom display roles и support staff roles — четыре разных понятия. Нельзя авторизовать Owner API по наличию пользовательского бейджа.
- Release/update signature не заменяет Authenticode стороннего ПО. SHA-256 внешнего package может отсутствовать, а подтверждение издателя зависит от установочного пути.
- Реальные credentials не являются частью проекта. Игнорируемые локальные `server-data`/`deploy` нельзя использовать для тестового запуска.

Конкретные дефекты, а не только архитектурные ограничения, собраны в `TECHNICAL_DEBT.md`.
