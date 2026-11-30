# Выпуск Rust Editor Helper

Состояние процесса: 25.11.2026. Подготовка разрешена; публикация нового релиза, deploy и удаление старых релизов требуют отдельного задания владельца. Tag/push не публикуют релизы. C# workflows заменены ручными Rust workflows.

## Подготовка без публикации

1. Выбрать версию. `eh-app`, `eh-setup`, `eh-updater` должны иметь одинаковый `version` в Cargo.toml. Stable — только `X.Y.Z`. Текущая `0.6.0-beta.13` предназначена для локального beta-кандидата, не является Stable.
2. Проверить `git status`, сохранить исходники отдельным commit. Скрипт подготовки допускает рабочие изменения, но записывает `sourceDirty`; публикация такого кандидата запрещена.
3. Из `rust/` выполнить `. .\env.ps1`, затем:

```powershell
.\tools\releases\prepare-release.ps1 -Channel beta -SigningKeyPath '<private key outside repository>' -OutputDir '<candidate directory>'
```

Для будущего Stable использовать `-Channel stable -Version X.Y.Z`. Скрипт запускает release gate, release-сборку клиента/setup/updater, упаковку, self-check, SHA-256, EHUPD1-подпись, независимую проверку подписи и установку/повторное обновление/удаление в TEMP. Сохраняет `release-manifest.json`, три release assets и `installer-test-*/checks.json`.

`-CiChecksPassed` разрешён только при `CI=true` и применяется workflow после обязательных security/tests jobs. Сам по себе он не доказывает прохождение проверок. Локально использовать обычный gate.

`test-installer.ps1` запускает только собственный EXE, использует отдельный `EDITORHELPER_USER_DATA`, случайный HKCU `Software\EditorHelperTests\release-*`, временные shortcuts и application directory. Проверяет сохранение пользовательских файлов и профиля. Не устанавливает стороннее ПО, не использует production SQLite. Отчёт сохраняется для проверки.

EHUPD1 — существующая ECDSA-подпись release metadata (version/hash/name), проверяемая доверенным ключом приложения. Она **не равнозначна Windows Authenticode**. Authenticode в текущем процессе не настроен. Нельзя просто дописать сертификат к EXE после упаковки: setup читает EHPAYLD1 trailer с конца файла. Перед добавлением Authenticode нужны совместимый формат и отдельные тесты SmartScreen/Windows trust/payload/self-check.

## GitHub Actions

- `.github/workflows/release.yml`: только `workflow_dispatch`, сначала security, tests, clippy, signed prepare. `publish=false` по умолчанию. Публикация — отдельный job с environment `stable-release`, точной `confirm_version` и явным `publish=true`.
- `.github/workflows/beta-release.yml`: ручная подготовка подписанного beta-кандидата, без release publication.
- `.github/workflows/security.yml`: reusable security gate; действия закреплены на commit SHA.

Нужны protected environments `release-signing` и `stable-release` с обязательным ручным reviewer; secret `UPDATE_SIGNING_KEY`; для публикации отдельный `RELEASE_GITHUB_TOKEN` с нужным доступом к public и recovery repositories, свежая короткоживущая Owner-сессия `STABLE_ADMIN_SESSION`, vars `RECOVERY_REPO`, `EDITORHELPER_PUBLIC_URL`. Настройки и secrets этой задачей не создавались. При проверке read-only список secrets/environments публичного repository был пуст. Не хранить ключи и сессии в исходниках или release notes.

## Публикация — только после отдельного разрешения

Сначала проверить будущие release notes, чистый source commit в целевом GitHub repository, настройки environments, резервное хранилище и HTTPS API. Развернуть новую серверную реализацию отдельной разрешённой операцией; проверить реальный `/start` отдельно.

```powershell
# Только предварительный план, без сетевой записи:
.\rust\tools\releases\publish-stable.ps1 -PreparedDir '<prepared stable>'

# После отдельного разрешения на точную версию:
.\rust\tools\releases\publish-stable.ps1 -PreparedDir '<prepared stable>' `
  -RecoveryRepository '<owner/recovery-repo>' -ApiBaseUrl '<https API>' `
  -NotesFile '.\docs\RELEASE_NOTES.md' -Publish -ConfirmVersion X.Y.Z
```

`EH_RELEASE_OWNER_SESSION` передавать только через окружение. Publisher проверяет manifest/hash/signature/чистый source, доступ Owner API и наличие нового installer-check endpoint. Делает внешний архив прежних релизов, загружает в отдельный recovery repository, скачивает и сверяет его; затем создаёт draft нового Stable, скачивает assets и сверяет hashes, публикует, проверяет анонимную загрузку, обновляет серверный Stable и вызывает Owner-only `POST /admin/api/updates/stable/installer-check`. Последний выполняет реальную проверку backend выдачи установщика без отправки Telegram-сообщений.

Если сбой произошёл после публикации, скрипт останавливается с явным сообщением; автоматически не удаляет и не перезаписывает релизы. Повторный выпуск того же tag запрещён. Следует вручную проверить GitHub/server state и при необходимости приостановить канал, сохраняя assets.

## Совместимость и откат

Публикация не меняет EHUPD1, EHPOL1, beta floor, updater health protocol или расположение пользовательских данных. Старые URL не меняются. Автоматического удаления релизов нет.

Локальный архив обеспечивает восстановление файлов, но не сохраняет доступность удалённого GitHub URL. Перед очисткой нужны внешняя проверенная копия, отдельный доступный recovery download path для клиентов, совместимая миграция старых клиентов и список точных удалений. См. [RELEASE_CLEANUP_PLAN.md](RELEASE_CLEANUP_PLAN.md). Рабочий bot cache не является recovery storage.

Telegram cloud Bot API допускает до 50 MB для `sendDocument`; EXE отправляется multipart, затем можно переиспользовать bot-specific `file_id`. `sendDocument` по HTTP URL поддерживает только PDF/ZIP, поэтому для большого EXE выдаётся кнопка с проверенным GitHub asset URL, а не попытка отправить EXE как URL-document. Источник: [Telegram Bot API](https://core.telegram.org/bots/api#senddocument). Используется консервативный порог 50 000 000 bytes.

## Проверки локально

```powershell
. .\rust\env.ps1
python .\rust\tools\releases\test_release_tools.py
powershell -NoProfile -File .\rust\tools\release-gate.ps1
# UI-сборка из rust/: cargo build --locked -p eh-app --features ui-script
powershell -NoProfile -File .\rust\tools\releases\test-logs-ui.ps1
```

Release gate сканирует историю Git и текущие tracked/untracked неигнорируемые исходники с редактированием результатов gitleaks. Точечное исключение известного публичного emoji hash не распространяется на другие файлы/секреты. Прежнее принятое исключение `RUSTSEC-2026-0387` остаётся явно включённым; прохождение gate не означает устранения этой upstream-уязвимости.
