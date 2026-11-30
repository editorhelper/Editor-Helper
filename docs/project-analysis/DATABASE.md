# Хранилища, миграции и сохранность данных

Проверка по исходникам 2026-11-24, ревизия `2e979dc`. Настоящие базы не открывались и не изменялись; ниже схема из DDL, моделей и тестов. «Каталог находится в SQLite» было бы неверным описанием проекта.

## Серверная карта данных

Общий корень — `EDITORHELPER_DATA_DIR`. В production его нужно задавать явно вне каталога бинарника. `config.rs::resolve_data_dir` также умеет находить существующие server-data выше output directory или использовать постоянный профиль, копируя прежние данные без удаления оригинала. Поэтому запуск серверного main без явной временной data directory нельзя считать read-only проверкой.

| Файл/папка | Содержание | Код |
|---|---|---|
| `identity.db` + WAL/SHM | Пользователи, bearer-хеши, challenges, привязки, роли, избранное и audit | `auth/identity.rs`, `auth/login.rs` |
| `support.db` + WAL/SHM | Тикеты, сообщения и доставка, сотрудники, bans, diagnostics | `telegram/support/store.rs` |
| `catalog.json` | Карточки, статусы, источники, основной/дополнительные packages, версии, репаки | `storage/model.rs`, `repository.rs` |
| `discovered.json` | Обнаруженные Bot API документы и polling offset | `storage/model.rs`, `telegram/bot.rs` |
| `autoimport.json` | Пройденные сообщения, группировка, fingerprints, состояния/ошибки, verify results | `autoimport/model.rs`, `autoimport/mod.rs` |
| `update-policy.json` | Каналы, pause/block/stable, глобальный rollback, история и встроенный список отчётов клиентов | `api/rollout.rs` |
| `files/` | Локально загруженные файлы и обложки | `sources/mod.rs`, `api/admin.rs`, `api/covers.rs` |
| `trash/` | До 200 удалённых карточек JSON | `storage/repository.rs` |
| `secrets.json`, `admin-token.txt`, `update-policy-key.pem` | Серверные секреты; не данные каталога | `config.rs`, `api/rollout.rs` |

Релизные установщики находятся в настроенных GitHub releases; SQLite не является release artifact store. MTProto Rust использует MemorySession, не полагается на сохранённый `mtproto.session`, хотя legacy/recovery документы упоминают такой файл.

## `identity.db`

`IdentityStore::open`: SQLite connection, busy_timeout 30 секунд, `PRAGMA foreign_keys=ON`, WAL. В процессе один Connection под Mutex; async callers используют `IdentityStore::run` → spawn_blocking. SQL значения передаются параметрами. Динамические имена таблиц/столбцов используются миграциями с константами, не напрямую пользовательским вводом.

| Таблица | Основные поля и ограничения |
|---|---|
| `users` | id AUTOINCREMENT; telegram_id UNIQUE nullable; display_name; role CHECK User/VIP/Owner; blocked/beta flags; created/last_login |
| `login_challenges` | request_id PK, code_hash, display_name, expires/consumed — development login |
| `telegram_auth_challenges` | request_id PK, Telegram identity, expiry/consume/confirm/decline, attempts, device_hash/label, request_ip, match_number, decline_reason, bot_chat_id |
| `sessions` | token_hash PK, user_id FK ON DELETE CASCADE, created/expiry/revoked; index user_id |
| `favorites` | PK `(user_id, resource_id)`, FK user→cascade, created; resource_id не FK на JSON-каталог |
| `audit_events` | id, actor_user_id nullable, action, target, details, created; index created DESC; actor без FK |
| `devices` | user_id PK/FK cascade, device_id_hash, label, bound/last_seen; максимум одна текущая привязка на пользователя |
| `device_unbind_attempts` | id, telegram_id, created; индекс по Telegram/date |
| `custom_roles` | id PK, name UNIQUE COLLATE NOCASE, permissions строкой через запятую, created |
| `user_roles` | PK `(user_id, role_id)`, оба FK cascade, granted_by/date |

Токен — 32 случайных байта base64, в БД только SHA-256. Device ID также хранится SHA-256. Это не JWT и не password database. Срок User 12 часов; Owner configurable, по умолчанию 4. `authenticate` проверяет revoked/expiry и актуальный blocked. Удаление привязки/блокировка отзывают сессии транзакционно. Challenges одноразовые; TTL по умолчанию 5 минут. `purge_stale` при создании Telegram challenge удаляет просроченные challenges старше часа и старые sessions старше 7 дней. Это opportunistic cleanup, не отдельный регулярный scheduler всего identity DB.

`ensure_configured_owner` синхронизирует владельца с Telegram ID конфигурации и понижает прочих Owner. VIP при открытии становится User; beta access отдельный флаг. Роли support не находятся в этих таблицах.

## Миграции identity

Отдельной системы numbered SQL migrations/`schema_migrations` нет. `initialize` создаёт отсутствующие таблицы и индексы, `add_missing_columns` смотрит PRAGMA table_info и добавляет поля, затем выполняет historical `upgrade_role_schema` и VIP normalization.

Исторические role schemas User/Admin/Owner и User/Admin/BetaTester/Creator требуют перестройки users. `upgrade_role_schema` отключает FK, в BEGIN создаёт users_new, копирует известные поля с mapping ролей, DROP/RENAME и COMMIT, при ошибке ROLLBACK; FK возвращает ON. Это настоящее разрушительное DDL внутри миграции, хотя в обычном актуальном состоянии миграции добавочные. Утверждение «все миграции всегда только additive» слишком сильное. Перестройка знает фиксированный набор users columns и не может автоматически сохранить неизвестные будущие columns при таком historical upgrade.

Тесты `identity.rs` и `tests/api.rs::older_server_accepts_newer_additive_schema` покрывают совместимость добавленных столбцов/таблиц и persistence сессии. Последний тест использует текущий бинарный код с добавленной будущей схемой; он не доказывает rollback на любой исторический server binary. `rust/tools/compat/compat.ps1` предназначен для C#↔Rust контракта на изолированной БД.

## `support.db`

Отдельный Connection/Mutex, busy_timeout 30 секунд, WAL/FK. API AppState и BotService открывают отдельные SupportStore к одному файлу; SQLite согласует их транзакции, но длительная запись может задерживать другой connection. В боте ряд вызовов выполняется синхронно из async handler.

| Таблица | Назначение |
|---|---|
| `meta` | key/value, schema=1; не полноценный журнал миграций |
| `tickets` | user_tg/chat/name, category/status/source, diagnostics, created/updated/user/staff/closed/reminded timestamps, assignee, topic/card IDs, purged |
| `messages` | FK ticket cascade, direction user/staff/note/system, author, kind/text/file refs/size/media_group, src/dst chat/message, delivered/attempts/error/date |
| `staff` | tg PK, role CHECK admin/agent, name, added_by/at |
| `user_state` | tg PK, mode/category/ticket/diagnostics/date |
| `bans` | tg PK, until/reason/by/date |
| `audit` | actor/ticket/action/details/date |
| `diagnostics` | одноразовый token PK, app user_id, tg, payload, date, used |

`messages UNIQUE(src_chat,src_message)` предотвращает повторное сохранение обработанного Telegram update. `add_message` обновляет ticket timestamps в одной транзакции с сообщением. Но create_ticket → set_state → add_message — несколько транзакций; сбой между ними может оставить пустое обращение. Вложения — Telegram file_id и metadata, а не blob в SQLite. Потеря доступа к Bot API/исходному сообщению может мешать повторной пересылке, даже если запись БД сохранена.

Retention по умолчанию 180 дней после closed. `purge` заменяет text/file_id/file_name на NULL, удаляет ticket diagnostics и отмечает purged, сохраняя номера/метаданные. Used/старше суток diagnostics удаляются. Очистка не удаляет copies в Telegram и не чистит все имена пользователей/audit. Пользовательские сообщения повторно отправляются сотрудникам до 10 попыток; staff failed entries автоматически не выбираются housekeeping.

## JSON-каталог и версии

`ResourceRecord`: id/slug/title/description, kind/application/category/tags, version/author, supported_versions, статус draft/published/scheduled/hidden, даты, source/banner, links/note. Основной `package` и `extra_packages` содержат постоянный 8-hex package ID, version, Telegram post URL и file references, mode/method, installer path/args, detection recipe, plugin target/host, portable exe, build/repack metadata, review/locked/pending flags.

Репаки не имеют отдельной SQL-таблицы: `InstallPackage::build` (`eh-shared/src/build_info.rs`) хранит kind/author/architecture/findings и метаданные анализа; одна карточка может объединять версии и сборки. Источник bytes не обязательно локален: MTProto package references содержат chat/message/document IDs. SHA-256 каждого полностью проверенного package file сохраняется рядом с его метаданными.

`ensure_package_ids` дополняет пустые/повторяющиеся ID; `migrate` дополняет статус. `ResourceRecord`, `InstallPackage`, `FileSourceRef` имеют serde flatten extra для неизвестных полей. Это улучшает forward compatibility. Но не все вложенные модели имеют extra: `PackageFile`, `InstallDetection`, верхний `CatalogData` неизвестные поля не сохраняют. Нельзя обещать lossless round-trip произвольной будущей схемы всего документа. В legacy `Storage/ResourceRecord.cs` и `Storage/InstallPackage.cs` нет JsonExtensionData: при записи старым сервером новые Rust-поля будут отброшены. Восстановление старого бинарника с записью JSON требует backup и плана возврата новых metadata.

`JsonFileStore::update` делает read/change/write под одним async Mutex. Запись: `<file>.tmp`, копия прежнего `<file>.bak`, rename; в кеше сверяются mtime/size. Повреждённый JSON переносится в `.corrupt-<timestamp>` и возвращается ошибка вместо молчаливой перезаписи. Отсутствующий/пустой файл трактуется как default. Следующий запуск после изоляции corrupt файла может создать default-каталог: сохранившийся corrupt нужно восстанавливать осознанно.

`.bak` — только предыдущая версия файла, не многошаговая история, не offsite backup. Нет fsync файла/директории, поэтому атомарность rename при завершении процесса не означает durability при внезапной потере питания. Межпроцессного lock нет; два сервера могут конфликтовать на `.tmp` и перезаписывать данные. `CatalogRepository::delete` вызывает `save_to_trash`, но её ошибки проглатываются: удаление продолжится даже без сохранения в корзину.

## Клиентские данные и обновления

Windows-клиент использует JSON/файлы под постоянным user-data root (`eh-client/src/paths.rs`, `settings.rs`, `favorites.rs`, `session.rs`, `install/ledger.rs`, `rollout.rs`). Там настройки, избранное, DPAPI session/device secrets, download/install ledger и update policy state; сервер не хранит полную локальную историю всех установок пользователя. Старый C# клиент имеет свои совместимые/legacy файлы и пути — детали в `CLIENT.md`.

Программа и пользовательские данные разделены: updater/setup заменяют application files, user root сохраняется. Это позволяет downgrade клиента, однако совместимость новых полей всех JSON ledger/settings нужно сохранять тестами. Rollback server не должен автоматически восстанавливать старую identity DB: иначе исчезнут новые пользователи/сессии; rollback бинарника и восстановление данных — разные операции.

## Резервное копирование и риски потери

`docs/RECOVERY.md` правильно использует SQLite `.backup` для identity.db в WAL-режиме и копирует JSON. Однако пример не включает **support.db**, files/trash и набор всех секретов/ключей; выполнение только этого runbook не восстанавливает поддержку и локальные resources целиком. Сервис регулярного offsite backup в исходниках не обнаружен, фактические timers VPS в этой сессии не проверялись.

Безопасная дальнейшая работа:

1. Эксперименты с БД — только на согласованной копии SQLite, сделанной backup API/`.backup` или при остановленном сервисе. Один `Copy-Item identity.db` активной WAL-БД не является гарантированно полной копией.
2. Сохранять обе SQLite базы, весь согласованный JSON state, files/trash и защищённые ключи отдельно с контролем доступа. Не открывать/печатать секреты для доказательства существования файлов.
3. До миграции иметь план forward/backward compatibility и restoration test. Не запускать production `build_state`/main ради smoke test с реальным DATA_DIR: initialization пишет данные.
4. Для отладки задавать `EDITORHELPER_DATA_DIR` и клиентский `EDITORHELPER_USER_DATA` во временные директории, использовать fake Bot API/PostStore.
5. Проверять foreign_key_check/integrity_check только на копии, а не выполнять repair/VACUUM/изменяющие PRAGMA в реальной базе без отдельной задачи.

Подтверждённые основные риски: пропуск support.db в recovery backup; одна `.bak` вместо истории; swallowed trash failures; multi-file workflow без транзакции; JSON межпроцессные гонки; неполное сохранение неизвестных вложенных полей. Наблюдений фактической потери production данных в этой сессии нет.
