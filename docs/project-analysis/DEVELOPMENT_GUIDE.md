# Безопасное продолжение разработки

Дата: 2026-11-24. Аудит исходного HEAD `2e979dc`. Начинать следующую сессию с корневого `AGENTS.md`, `git status --short` и этого руководства. Полная карта — `ARCHITECTURE.md`, первоочередные дефекты — `TECHNICAL_DEBT.md`.

## Выбор реализации

Постоянное указание пользователя после аудита: **вся дальнейшая работа ведётся с Rust-версией**. Windows UI — `rust/crates/eh-app` (Slint); бизнес-логика — `eh-client`; сервер/бот — `eh-server`; setup/updater — соответствующие Rust crates. C# сохранён как историческая справка: не развивать, не синхронизировать и не запускать его suites по умолчанию без отдельной задачи. Удаление legacy также не подразумевается. Общая HTML/JS-админка физически лежит в старой серверной директории, но используется Rust и остаётся в рабочем контуре.

Перед изменением проследить полный путь: Slint callback → app controller → eh-client service/model → API handler → repository/storage. Для установки дополнительно пройти recipe → downloader/extractor/worker → launcher/copy → detector/ledger/uninstaller. Для API/JSON сохранять пользовательские данные и совместимость нужных Rust-версий; поддержку C# не считать обязательной целью без отдельного требования. Авторизацию/updates менять вместе с проверками отказов, а не только happy path.

## Окружение и сборка

Windows-сессия должна быть запущена с правами администратора согласно пользовательским правилам. В этом аудите фактическая membership Administrator проверена, результат True. Сам клиент имеет обычный execution level, elevated workers запускаются отдельно; не менять это ради удобства теста.

Из корня репозитория:

```powershell
Set-Location rust
. .\env.ps1
cargo test --locked -p eh-shared -p eh-server -p eh-client -p eh-setup -p eh-updater
cargo test --locked -p eh-cover -p eh-app
cargo build --locked -p eh-app -p eh-updater
cargo clippy --locked -p eh-shared -p eh-server -p eh-client -p eh-updater -p eh-setup --all-targets -- -D clippy::correctness -D clippy::suspicious
```

`env.ps1` добавляет rustup/MinGW/zig в PATH и задаёт CARGO_TARGET_DIR/jobs. В данной машине Rust 1.100.0, GNU target, .NET SDK 8.0.425. `rust-version=1.85` workspace не является доказательством сборки всех текущих dependencies на MSRV: отдельный такой run не выполнялся. CI устанавливает stable, rust-toolchain pin отсутствует. На другом компьютере локальные пути MinGW в env.ps1 потребуется настроить.

Для production binaries без запуска/деплоя:

```powershell
cargo build --locked --release -p eh-app -p eh-setup -p eh-updater
# На Linux для Linux server:
cargo build --locked --release -p eh-server
```

В этом аудите выполнялась debug/dev сборка, полный release packaging не выполнялся. Rust distribution делает `rust/tools/setup/make-dist.ps1` с отдельным release gate и своим signing key; не запускать его автоматически как «обычную проверку»: он собирает/проверяет EXE, меняет output, может чистить build cache. `.github/workflows/release.yml` и beta-release пока выпускают C#, не Rust.

Legacy suites из корня — историческая справка, запускать только при отдельной необходимости:

```powershell
dotnet run -c Release --project 'Editor Helper Client/tests/EditorHelper.Tests/EditorHelper.Tests.csproj' --nologo
dotnet run -c Release --project 'Editor Helper Server/tests/EditorHelper.Server.Tests/EditorHelper.Server.Tests.csproj' --nologo
dotnet run -c Release --project 'Setup/tests/EditorHelper.Setup.Tests/EditorHelper.Setup.Tests.csproj' --nologo
```

Выполнять эти команды последовательно: server tests ссылаются на client project, параллельные WPF builds могут конфликтовать на MarkupCompile.cache. Обычный `dotnet test` не заменяет console runners. Убрать `EH_REAL_TG` из окружения дочернего запуска, иначе C# server suite переключается на настоящую Telegram-интеграцию. Tests используют отдельные user-data/temp paths, test HKCU keys и fake launcher; setup process tests запускают известную копию системного ping.exe в temp, не неизвестный сторонний installer.

## Изоляция данных и сервисов

- Для клиента всегда задавать отдельный `EDITORHELPER_USER_DATA`. По умолчанию Rust/WPF разделяют реальный `%LOCALAPPDATA%\EditorHelper`.
- Для server main явно задавать новый `EDITORHELPER_DATA_DIR`. Auto-resolution умеет находить реальную базу выше bin; `build_state` выполняет schema/catalog migrations и не является read-only операцией.
- Тестовый server только `127.0.0.1`, Development, fake BotApi/PostStore или отключённый polling/Telegram. Не наследовать production token, owner ID, keys/API hash. `ServerConfig` для localhost fixtures предпочтительнее запуска общего server main.
- Один poller на Bot Token, один writer process на JSON data root. Не поднимать legacy и Rust одновременно на реальных data/token. Нельзя использовать ignored `server-data`, `deploy` и реальные локальные БД как fixtures.
- Никаких неизвестных installers, production deploy/restart, действительных сообщений пользователям и нагрузочных probes без отдельной задачи.

Короткий UI smoke можно проводить копией собранного EXE с синтетическим local каталогом, временным profile, `EH_ALLOW_SECOND_INSTANCE=1`, `EH_NO_ACTIVATE=1`, `EH_SNAPSHOT_DIR` и `EH_SNAPSHOT_PAGES`. Snapshot facility снимает только своё окно и завершает event loop; это безопаснее скриншота рабочего стола. Не включать install/update actions. Файловые/registry probes клиента остаются read-only, cache cleanup направлен в временный profile.

## SQLite и JSON

`identity.db` и `support.db` работают в WAL. Для экспериментов делать согласованный SQLite backup API/`.backup` либо копию при остановленном writer; отдельный copy одного живого .db может потерять WAL. Изменяющие PRAGMA/migrations/VACUUM/repair запускать только на копии.

До миграции нужен restoration test обеих БД и JSON/files. Не восстанавливать старую identity поверх новой только ради downgrade бинарника: пропадут новые пользователи/сессии. Историческая миграция ролей пересоздаёт users; additive compatibility нужно проверять для конкретного old binary. C# writer теряет неизвестные Rust metadata каталога. `docs/RECOVERY.md` пока не включает support.db в backup recipe — учесть вручную при планировании будущей исправляющей задачи.

JSON `.bak` не заменяет полный backup. Разделять атомарность замены файла, межпоточный RMW lock и межпроцессные guarantees. Сохранение новых полей должно выдерживать старый reader/writer, либо требовать явно ограниченной совместимости. Файлы с corrupt policy нельзя автоматически считать отсутствием ограничений без принятого решения об отказе.

## Авторизация, роли и обновления

Проверки доступа остаются на сервере. Системный Owner, beta flag, custom role и support staff — разные модели. Сохранять one-time challenge/device binding/expiry/number match/subscription complete/blocked+revocation. Проверять owner/user/anonymous, wrong device, повтор/expiry и отозванные права. Токены не печатать в ошибках и diagnostics; в тестах только очевидные fake values.

Подпись релиза и подпись политики имеют разные ключи. Не ослаблять SHA/ECDSA, channel/audience/seq/expiry/affected/floor, version/path validation updater ради тестового стенда. Новые trusted keys добавлять через согласованную ротацию. Сохранить bundled updater в payload и отделение user-data от application directory. Setup recovery, updater failure recovery и global rollback — три связанных, но разных сценария.

## Результаты проверок этого аудита

| Проверка | Результат 2026-11-24 |
|---|---|
| Основные пять Rust packages | **260 tests passed**, 0 failed, 0 ignored |
| `eh-app`, `eh-cover` | **15 tests passed** (6 app + 9 cover), 0 failed |
| C# client runner | **507 checks passed**, 0 failed |
| C# server runner | **844 checks passed**, 0 failed |
| C# setup runner | **219 checks passed**, 0 failed |
| `cargo build --locked -p eh-app -p eh-updater` | PASS; Slint deprecation/layout warnings, unused diagnostic helpers, MinGW multiple manifests warning |
| Clippy correctness/suspicious, пять packages, all-targets | PASS, exit 0; стилистические/unused предупреждения остаются |
| Изолированный Slint UI smoke | Четыре самоснимка home/all/detail/settings просмотрены; процесс завершился сам, exit code wrapper не получен; без сетевого production и installers |
| Проверка public signing keys | PASS для C#, Rust release, repository PEM и policy PEM |
| Admin JS `node --check` | PASS |
| `node scripts/admin-updates-smoke.js` | PASS, 11 checks; fake DOM, не браузерный E2E |
| actionlint | PASS, exit 0; shell semantic bug ниже при этом остаётся |
| Raw cargo-audit | FAIL: 1 vulnerability RUSTSEC-2026-0387, 8 unmaintained warnings |
| cargo-deny | PASS с принятой в deny.toml advisory exception и license warnings |
| gitleaks full Git history | exit 1, 62 commits, один подтверждённый false positive SHA-256 emoji |
| gitleaks tracked HEAD snapshot | exit 1, тот же false positive |
| gitleaks новых `docs/project-analysis` | PASS, секретных срабатываний нет |
| Security workflow trigger guard | Статически воспроизведены self-matches строк 73/75, команда гарантированно exit 1 |

Общий Rust итог библиотечных/локальных тестов: **275**. C# checks — assertions собственного runner, их нельзя представлять как 1570 отдельных xUnit test cases. Первая параллельная попытка C# server build столкнулась с lock WPF cache; после завершения client build последовательный повтор прошёл. Это конфликт запуска проверки, не подтверждённая ошибка серверного приложения.

Финальная проверка документов: все 13 требуемых Markdown-файлов присутствуют, относительные ссылки существуют, UTF-8/границы code fences/отсутствие trailing whitespace проверены. `git diff` и staged diff исходных отслеживаемых файлов пусты. В status появились только корневой `AGENTS.md` и новая директория документов в дополнение к исходным `ava.jpg`/`ralph-test.txt`; коммиты не создавались.

Подробные raw логи сохранены в `%TEMP%\editor-helper-analysis-*-20261124.log`, redacted scanner JSON и `editor-helper-analysis-ui-summary-20261124.json` — рядом. Summary указывает временную папку с четырьмя PNG; peak sampled working set 147.6 MiB/private bytes 208.9 MiB не является release benchmark. Они локальные и не коммитятся. Полный release gate и GitHub jobs как удалённый CI run не выполнялись: их отдельные шаги проверены, а known failures явно зафиксированы. Новые diagnostics не включают настоящие секретные значения.

## Что покрывают тесты и чего они не доказывают

Rust test API поднимает настоящий localhost Axum/fake Telegram/GitHub, e2e клиента использует настоящий TCP/download/archive bytes, launcher подменён. Есть device/RBAC/redteam, Range/resume/multipart/bombs, copy/portable/uninstall plans, requirements, signed update/rollback и support/idempotency/emoji. Updater tests используют fake Platform; setup engine — temp files/HKCU и fault checkpoints.

`older_server_accepts_newer_additive_schema` не запускает каждый historical binary. `global_rollback_end_to_end` не разворачивает настоящий signed GUI distribution на production. Отдельные `rust/tools/rollback/*e2e.ps1`, compat и UI flows существуют, но не все выполняются CI и не все безопасны без подготовленного стенда. В этом аудите rollback installer scripts не запускались.

Не проверены фактические привилегии бота/VPS, production backup automation, аппаратная плавность на iGPU, перенос между разными DPI/Hz, настоящие installer/uninstaller и восстановление при реальном отключении питания. Runtime smoke и build не являются гарантией отсутствия ошибок. Конкретные недостающие regressions перечислены в `TECHNICAL_DEBT.md`.

## Минимальная проверка будущего изменения

1. Зафиксировать `git status` и выбранный runtime/контракт; не перетирать чужие изменения.
2. Прочитать профильный документ и пройти вызываемые функции до файлов/БД/Windows API.
3. Для риска данных/auth/install/update сначала спланировать негативный regression test на fake/temp.
4. Выполнить относящиеся suites и build; для web проверить JS/DOM, для UI — изолированный визуальный сценарий.
5. Проверить diff, новые зависимости/лицензии, secret scan и backward compatibility затронутого формата.
6. Описать результаты и реальные ограничения; deployment/publication/secret changes не подразумеваются обычной правкой кода.
