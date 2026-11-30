# Установка и удаление

Исследован код среза `2e979dc` (24.11.2026), без запуска настоящих установщиков, изменения реестра или установленного ПО. Установка программ из каталога и установка самого Editor Helper — разные системы: здесь описан каталог; `eh-setup`/`eh-updater` разобраны в `UPDATE_AND_ROLLBACK.md`.

## Карта исполнения

```mermaid
flowchart LR
  UI[eh-app detail / quick actions] --> REQ[requirements: редактор и версия]
  REQ --> M[InstallManager]
  M --> DL[Downloader: файлы / Range / повторы]
  DL --> V[Размер и доступный SHA-256]
  V --> EX[ZIP / 7z / отдельный RAR worker]
  EX --> CH{InstallMethod}
  CH --> I[Installer: выбор / подтверждение / процесс]
  CH --> P[Portable: выбор папки / копирование]
  CH --> C[Copy: цель редактора / UAC при необходимости]
  CH --> MAN[Manual: файлы и инструкция]
  I --> DET[ProgramDetection / SystemProbe]
  P --> DET
  C --> DET
  DET --> LED[installed-apps.json / installed-programs.json]
  LED --> U[План удаления: файлы журнала или Windows uninstaller]
  U --> CHECK[Повторная проверка результата]
```

## Данные и единый движок

`eh-client/src/model.rs::Resource` объединяет карточку и `ResourcePackage`: файлы, версия/сборка, способ, installer path/args, portable exe, target и detection. `for_package` создаёт отдельный variant id. `eh-shared/src/install_recipe.rs` задаёт `InstallMethod::{Installer,Portable,Copy,Manual}` и `TargetKind`; `package_plan.rs::plan` определяет файловый сценарий, наборы томов и недостающие части.

`eh-client/src/install/installer.rs::install` — действительно общий pipeline: safety preflight → download → verification → extract → выбранный method → detection → cleanup. Отдельных алгоритмов «скачать Photoshop», «распаковать After Effects» в этом пути нет. Знания о семействах продуктов и редакторах вынесены в `eh-shared/build_info.rs`, recipes, `eh-client/requirements.rs`; это данные/эвристики поверх общего процесса, а не полностью универсальная установка любого ПО.

До скачивания отклоняются build findings с Severity::Block, запрещённые executable filenames и неполные архивные наборы. Фильтр имени/сборки не является антивирусом. Пакет без автоматического рецепта честно заканчивается Manual. Парольные архивы не поддерживаются.

## Скачивание и очередь

`install/downloader.rs::Downloader` пишет поток в `<name>.part`, возобновляет Range, сверяет точный размер, переименовывает готовый файл. До получения оценивается свободное место с резервом 200 MiB. Файлы одного пакета скачиваются последовательно; временные ошибки повторяются до 6 попыток с backoff, 401/404 получают отдельные сообщения. Если сервер игнорирует Range, файл пишется заново. Progress throttling — около 200 мс.

Рабочая папка `%LOCALAPPDATA%\EditorHelper\installs\<safe variant id>` содержит `download/`, `extract/`, `package.json` и `.complete`. Неудачная/отменённая операция оставляет скачанное для повтора. `cache.rs` удаляет незавершённые работы старше 3 дней и использованные update installers после grace period; активные задачи исключаются. Это также означает, что файлы для Manual внутри этого кэша нельзя считать постоянным пользовательским хранилищем.

`manager.rs::InstallManager` запрещает две активные операции с одним variant id, хранит progress/snapshots и уведомляет UI. Другие ресурсы запускаются сразу через Tokio: FIFO-очереди, общего semaphore и персистентного списка исполняемых задач нет. После перезапуска восстанавливаются части файлов, но не продолжается сам уже запущенный installer.

## Проверка файлов и распаковка

`installer.rs::Job::download` проверяет размер каждого файла и SHA-256, если поле `sha256` задано строкой длины 64. Отсутствующий hash не блокирует установку. Этот hash получен от каталога/серверной проверки, он не заменяет цифровую подпись релиза Editor Helper.

`extractor.rs` поддерживает RAR (включая solid, старые `.r00/.r01` и `.partN.rar`), ZIP/7z и составные потоки томов `.zip.001`, `.7z.001`; `MultiFile` читает тома без склеивания всего содержимого в RAM. Архивы обрабатываются с первого тома. ZXP отдельно распаковывается как ZIP для CEP.

`safe_target` отклоняет абсолютные пути, colon/drive, `.`/`..`, зарезервированные DOS имена; listing проверяет ссылки/reparse и пути до записи. Есть предел `MAX_ENTRIES = 200_000`, проверка свободного места и ограничение фактически выведенных bytes объявленным размером для потокового копирования. Нет основания называть любую распаковку беззащитной, но отдельного sandbox с пониженными правами для native UnRAR нет.

RAR выполняется через `worker.rs::extract_in_worker`: тот же EXE с `--eh-extract-worker`, JSON job в stdin, текстовый progress в stdout; это обход native crash при многотомной обработке в неосновном потоке. Отмена завершает worker. Патчи vendored UnRAR в `rust/vendor` являются существенной частью сборки; нельзя просто заменить их upstream crate без регрессии многотомности.

Изучены именно сопровождаемые проектом участки, а не весь third-party vendor: `rust/vendor/unrar/src/open_archive.rs:515` в `UCM_CHANGEVOLUMEW` читает UTF-16 имя следующего тома до первого NUL с пределом 2048 вместо прежнего копирования полного буфера; комментарий связывает это с чтением за границей и плавающим падением. `rust/vendor/unrar_sys/build.rs:1` добавляет Windows powrprof/shell32/advapi32, не запрашивает отдельный pthread для MinGW (статический winpthread приходит от toolchain), а для non-Windows линкует pthread; C++ собирается через cc с `cpp_link_stdlib(None)`, RAR_SMP/RARDLL. `[patch.crates-io]` в `rust/Cargo.toml` перенаправляет обе зависимости на эти каталоги. Патч не устраняет потребность в отдельном RAR worker: это два независимых обхода проблем.

## Installer, portable и плагины

`locator.rs::find` сначала уважает проверенный относительный installer_path, затем ранжирует EXE/MSI (setup/install/autorun, глубина). Неоднозначность передаётся пользователю; выбор проверяется по списку кандидатов. Заблокированные filenames исключаются.

Перед EXE/MSI `Job::confirm` вычисляет SHA-256, получает `WinVerifyTrust` signature state, показывает сборку, args и предупреждения. Без callback подтверждения запуск невозможен. Unsigned/Invalid не запрещаются безусловно: UI допускает осознанный Run anyway. `runner.rs` ждёт дерево процессов (baseline PIDs, новые потомки, проверка установленного), а не только стартовый bootstrapper; последняя проверка длится ещё до 15 секунд. Exit code 0 сам по себе не означает Installed: без доказательства результат Unconfirmed, с явными правилами и отсутствием программы — Failed.

Portable: `portable_step` выбирает главный EXE (configured/name/user choice), спрашивает папку, копирует дерево в подпапку с названием продукта, запоминает EXE и все созданные файлы/директории. Автозапуска portable EXE здесь нет.

Copy: `copy_step` получает payload/target, ищет редактор и выбирает подходящую версию; если совместимой нет, явно предлагает выбор другой. `copier.rs::target_folder` знает AE scripts/ScriptUI Panels/plugins/presets, Photoshop scripts/plugins и CEP extensions. Расширения главного payload определяются TargetKind; EXE/MSI/Windows scripts/известные активаторы не копируются в Adobe. CEP ищется по `CSXS/manifest.xml`. Если вместо плагина найден его installer, pipeline переключается на общий Installer.

Для защищённой папки запрашивается подтверждение и UAC; отдельный `--eh-copy-worker` заново ограничивает источник папкой installs, цель — разрешёнными Adobe roots, тип файла — фильтром. Эти ограничения лексические; canonical/reparse-валидация не реализована (см. риски ниже).

`requirements.rs` содержит таблицу AE, Photoshop, Premiere Pro, Illustrator, Resolve, Blender, Cinema 4D; источники — uninstall registry, App Paths, стандартные папки, EXE/version metadata. Перед установкой UI различает missing/incompatible/unknown; автоматического развёртывания VC++/DirectX/других runtime dependencies как общего менеджера пакетов здесь нет.

## Обнаружение установки

`detector.rs::detect` возвращает Unknown/Installed/NotInstalled по главным files/EXE, uninstall name, registry key и min/max version. `RealSystem` читает 32/64-bit HKLM/HKCU, App Paths и ограниченные program folders; expensive lists кэшируются 10 секунд с фоновым refresh. После своей установки/удаления вызывается invalidate.

`program_detection.rs::rules_for`: явные правила карточки → запомненные признаки → осторожная эвристика названия/папки. Для Portable/Copy/Manual без запомненного состояния heuristics uninstall name не используются. `installed-programs.json` хранит uninstall name либо `files:`/`exe:`; `installed-apps.json` (`ledger.rs`) содержит method, files, dirs, root, version, elevation, installed timestamp. Это локальный учёт установок, не детальная хронология каждого шага/ошибки.

## Удаление реально реализовано

UI использует единую точку `eh-app/src/app/uninstall.rs::request_uninstall`: фоновый план → перечень действий → подтверждение → `InstallManager::start_uninstall`. Путь существует на карточке, странице программы и в Installed.

`install/uninstaller.rs::plan` выбирает:

1. Files из ledger для Copy/Portable: удалить перечисленные файлы, затем только пустые созданные приложением директории. Соседние/новые пользовательские файлы сохраняются, пока они не совпадают с учтёнными путями.
2. Windows uninstaller из `UninstallString`, либо системный `msiexec /x {GUID}`. Скачанный каталог не задаёт команду удаления; допускаются существующий абсолютный EXE или известные system tools. Запускается без shell command interpreter.
3. Старый copy без полного ledger: только запомненные основные файлы; старый portable без перечня files — manual. При отсутствии надёжного способа — Unavailable и переход к Windows Settings/папке.

Перед файловым удалением проверяются EXE работающих программ. UAC delete worker повторно ограничивает пути Adobe roots; рекурсивного удаления папки редактора нет. После операции проверяются оставшиеся files и detection; только затем удаляются локальные записи. Поэтому это рабочая реализация удаления, но не гарантированное удаление каждого произвольного продукта.

## Отмена и подтверждённые проблемы

| Приоритет | Доказательство в коде | Последствие/граница |
|---|---|---|
| Высокий | `copier.rs::copy_files`: безусловный `std::fs::copy`; `installer.rs::record_files` после полного copy | Существующий script/preset/portable file перезаписывается без backup; последующее удаление считает путь своим. Частично скопированное при ошибке не откатывается и может не попасть в ledger. |
| Высокий | `installer.rs::fingerprint` содержит только name:size; `Job::extract` доверяет существующему `.complete` | Замена архива с тем же именем/размером, но другим SHA-256 не инвалидирует распакованное дерево. После успешного скачивания нового архива возможно использование старого EXE; hash скачанного и запускаемый cache не связаны. Вывод по control flow, без запуска вредоносного файла. |
| Высокий | `ledger.rs::{put,remove}` и `program_detection.rs::{remember,forget}` делают read-modify-write между разными mutex guards | Параллельные операции разных ресурсов могут потерять запись другой операции; забытое installed ПО невозможно корректно удалить по ledger. Возможность гонки подтверждается структурой блокировок, стресс-прогон не делался. |
| Высокий | `uninstaller.rs::delete_elevated`: имя `delete-<process id>.json` | Два удаления разных ресурсов через UAC в одном процессе делят job/result файл. `InstallManager` не сериализует такие ресурсы. Возможны подмена задания друг другом и неверный результат. |
| Средний/высокий | `uninstaller.rs::find_entry`: desired version match `.or(hits.first())` | При broad uninstall_name и отсутствии совпавшей версии выбирается другая запись; может удалиться другая версия программы. Условия зависят от detection metadata/содержимого реестра. |
| Средний | `copier.rs::copy_files` и Files-ветка uninstaller не принимают CancelFlag | Cancel в середине копирования/файлового удаления не прерывает их; для Windows installer отмена намеренно прекращает только ожидание и не завершает чужой процесс. Это не transactional cancel. |
| Требует проверки | `validate_job`/`validate_delete_job`: lexical prefix/`..` checks без canonicalize/проверки existing reparse ancestors | Junction или изменяемый job между validation/use может вывести фактическую операцию за lexical roots. Эксплуатация и Windows-specific path edge cases в этой проверке не воспроизводились. |

Ledger также хранит пути без hash фактически поставленного файла: пользовательская замена файла по тому же пути позже всё равно будет удалена. Сценарий ownership/backup при переустановке следует проектировать явно, а не считать безопасным по одному наличию ledger.

## Отдельный старый путь и тесты

Обычный `download_url` использует `eh-client/src/file_download.rs`, а затем `installation.rs::install_resource`: для отдельных файлов запрещено молчаливое перезаписывание, installer показывается вручную. Он не использует общий ledger пакета. Это подтверждённое дублирование, сохранённое для совместимости форматов.

C# `Services/Install/PackageInstaller.cs`, `PackageDownloader.cs`, `ArchiveExtractor.cs`, `InstallerRunner.cs`, `ProgramDetection.cs` — отдельная прежняя реализация pipeline; она не имеет автоматически всех новых гарантий Rust. Не следует переносить выводы одного runtime на другой.

Изучены `eh-client/tests/install.rs`: resume/disconnect, проверенный SHA-256, реальные fixtures ZIP/RAR/7z/multipart, небезопасный ZIP, missing volume, `one_engine_for_every_install_kind`, `uninstall_removes_only_what_editor_helper_installed`. Последний проверяет сохранение соседних/добавленных файлов, busy-editor, portable, fake uninstall, отмену UAC, отсутствие uninstaller, MSI. В `tests/e2e.rs` настоящий TCP client↔server и архивы, но Telegram и запуск installer подменены. Эти тесты не покрывают реальные UAC concurrency/junction, существующий файл перед copy, потерю ledger при гонке и инвалидирование `.complete` при смене hash.
