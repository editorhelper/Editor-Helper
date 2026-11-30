# Интерфейс, Motion и производительность

Срез `2e979dc`, 24.11.2026. Анализ стоимости и управления ресурсами по исходникам дополнен коротким изолированным UI smoke. Нагрузка production, запуск настоящего стороннего installer и измерение на встроенной графике не выполнялись. Комментарии с прежними числами FPS/мс — исторические наблюдения авторов кода, не результаты данного аудита.

## Motion Design System

Актуальный UI: `rust/crates/eh-app/ui/theme.slint` (`Theme`, `Motion`), `widgets.slint`, `card.slint`, `cover.slint`, `app.slint`, `detail.slint`, `installed.slint`. Предыдущая WPF-система — `Editor Helper Client/Ui/Motion.cs`, `Palette.cs`, `SpaceBackground.cs`, `Resources/Styles.xaml`. Rust сохраняет концепцию общей палитры и согласованных кривых/длительностей, но не исполняет WPF animations.

`ResourceCard`: cascade opacity/rise при появлении, подъём 2 px при hover, glow из нескольких прозрачных rectangles, масштаб 0.985 при press, короткое появление при поиске. Drop-shadow у движущейся карточки намеренно заменён простыми слоями: комментарий указывает на ранее дорогую blur-перерисовку в femtovg. Быстрые кнопки появляются поверх обложки, не меняя layout. Slint FocusScope и accessibility labels покрывают базовую клавиатурную активацию.

`app.slint` и `detail.slint` ведут переход карточка→страница с «перелётом» обложки. Modal/menus/toasts используют общую Motion и opacity/transform; `App::dismiss_toast` сначала отмечает leaving, затем удаляет строку. Installed обновляет одну VecModel: новые строки появляются, удалённые уходят, не пересоздавая все строки после каждой операции.

## Обложки: CPU-подготовка и GPU-композиция

`eh-cover::render_layers` рисует tiny-skia слои один раз на продукт в blocking worker, `cover_art.rs::to_art` передаёт premultiplied RGBA Slint. SCALE=0.5 от 1280×720; layers обрезаны по содержимому. Слои и flat composition хранятся в памяти до выхода. `cover.slint::AnimatedCover` в покое каталога использует flat image; hover/entrance/ambient комбинируют готовые textures через transform/opacity, не пересчитывая каждый glow на CPU.

Для detail есть отдельные вступления full/settle и более медленное ambient движение. Обычная пользовательская обложка получает zoom/parallax целого изображения. `Theme.motion` отключает motion, `Theme.lite` убирает второстепенные эффекты; комментарий и условные ветки cover дают статичное изображение для упрощённого случая.

Нельзя описывать весь UI как «только GPU»: фон растеризуется на CPU, изображение декодируется на CPU, layout и обновление models выполняются CPU. GPU/renderer затем композиционирует изображения. `main.rs` по умолчанию выбирает winit; `EH_RENDERER` позволяет диагностику software/другого доступного backend.

## Фон и частота кадров

`src/background.rs::SpaceBackground` — tiny-skia растр частиц, связей и sparkles в физических пикселях окна; nebula рисуется отдельно в уменьшенном масштабе 1/8. `NETWORK_LIMIT=64`, `MAX_LINKS_PER_FRAME=150` ограничивают связи. Число частиц зависит от площади и ограничено. `govern` снижает частоту по наблюдаемой стоимости; это уже реализованная адаптация, а не план.

`App::start_background` запускает Slint timer каждые 4 мс; `background_tick` ограничивает фактическую отрисовку до min(refresh Hz,60), около 6 FPS для неактивного окна, останавливает фон при сворачивании/resize, рисует статичный кадр при выключенных эффектах. Растр stars копируется в SharedPixelBuffer и передаётся в Slint; на HiDPI/большом окне стоимость растёт с числом физических пикселей. Например один RGBA 3840×2160 буфер — около 31.6 MiB; это оценка размера буфера, не измерение working set приложения.

Cover clock обновляется примерно каждые 15 мс, ambient — 50 мс активно /125 мс неактивно, не обновляется при минимизации. Общий 4-мс таймер продолжает просыпаться и при выключенных эффектах; cover clock меняется до early return фона. Это подтверждённые лишние wakeups, но нельзя приписывать им произвольную загрузку CPU без измерения.

`src/perf.rs::install` устанавливает rendering notifier; после 90 достаточно частых кадров (interval <50 мс), median render >14 мс включает lite до конца сеанса. Он измеряет BeforeRendering→AfterRendering, не всю очередь UI/event loop, не отдельный GPU timer. Поэтому занятый UI до BeforeRendering или длинные interval не обязательно отражаются в этом пороге. Рендер быстрее 20 FPS — условие сбора busy samples: крайне медленный renderer может не накопить выборку таким способом.

## Подтверждённые узкие места

| Приоритет | Источник | Практическое значение |
|---|---|---|
| Высокий | `cards.rs::fetch_cover`: `response.bytes().await` перед проверкой <=8 MiB | Лимит применяется после полного получения body; большой ответ уже занял RAM. На число параллельных cover requests отдельного semaphore нет. |
| Высокий/средний | `cards.rs::decode_cover`: полное `image::load_from_memory` до resize | Нет собственных pixel/dimension limits до decode; маленький compressed image может требовать большой decoded allocation. Затем исходный RGBA и новые pixels способны сосуществовать. |
| Средний | `App.covers`, `covers_generated`, `cover_art` — HashMap без eviction | После просмотра новых продуктов память не освобождается до выхода. Комментарий cover_art оценивает сцену в 2–3 MiB/программу; это ориентир автора, не замер. Вместе хранятся raster и слои, flat и GPU copies. |
| Средний | `file_download.rs::verify_checksum` читает файл целиком через `std::fs::read` | Для обычного download_url checksum требует RAM размера всего файла, в отличие от streaming hash пакетного pipeline (`install/hash.rs`). Гигабайтный download может вызвать резкий рост working set. |
| Средний | `cards.rs::cover_for` вызывает sync decode внутри async task, не `spawn_blocking` | Несколько тяжёлых decode занимают четыре Tokio worker и задерживают сеть/прочие async tasks. UI прямо не блокируется, но его данные приходят позже. |
| Средний | `background_tick` рисует tiny-skia на UI-потоке и копирует full-window pixels | Большие окна/HiDPI повышают CPU и memory bandwidth; GPU-композиция не устраняет CPU стоимость фона. Есть governor и frame cap, поэтому проблема требует замера на целевом устройстве. |
| Низкий/средний | Поиск/метки карточек используют все загруженные resources, build_rows и локальные probes | CHUNK=30 уменьшает число видимых элементов, но запрос каталога/parse/clone не является серверной пагинацией. Много карточек/версий усиливает стоимость фильтрации и клонирования. |

Это перечень мест для измерения и ограничений, а не утверждение о воспроизводимой утечке памяти. Retained cache — преднамеренное удержание, которое становится проблемой при росте каталога. Источников с доказанной неограниченной native-handle leak в этом анализе не установлено.

## Перетаскивание, мониторы и DPI

`src/window.rs` использует Win32 subclass: WM_NCCALCSIZE, WM_NCHITTEST, DWM corners/shadow, системные Aero Snap/minimize. Во время Windows modal move loop отдельный SetTimer(10ms) через WM_TIMER продвигает Slint timers/animations (`on_modal_tick`), а resize отдельно останавливает дорогой фон. Hit-test переводит topbar metrics в physical pixels, учитывает DPI и signed coordinates, что важно для мониторов слева/сверху основного.

Есть `EH_WINDOW_POS` (физические x,y), `EH_NO_ACTIVATE`, сценарий simulate_move и snapshot facilities. Однако `window.rs::refresh_rate` использует `EnumDisplaySettingsW(NULL,...)`, то есть основной дисплей, вызывается при App::start и сохраняется в `App.hz`; частота монитора после переноса окна не перечитывается. При cap 60 это чаще второстепенно, но комментарий «текущий монитор» шире фактической реализации. Нельзя гарантировать отсутствие DPI/layout проблем при нескольких мониторах без live-проверки.

## Проверки и границы доказательств

В этой сессии debug/dev EXE собран и скопирован во временную `eh-analysis-ui-<random>/app`, профиль задан через `EDITORHELPER_USER_DATA`, каталог local — четыре синтетических Program карточки без thumbnail URL, download source и package. API URL профиля — loopback port 1; remote session и обновления не запускались. `EH_ALLOW_SECOND_INSTANCE=1`, `EH_NO_ACTIVATE=1`, snapshot pages home/all/first-detail/settings, задержка 3000 мс. Сняты и визуально просмотрены четыре PNG 1416×899: главная, сетка карточек, detail и настройки отрисовались, stdout/stderr без диагностик, процесс завершился самостоятельно после последнего snapshot. PowerShell wrapper не получил exit code, поэтому код 0 не утверждается.

За 25 выборок с шагом 500 мс максимум sampled working set **147.6 MiB**, private bytes **208.9 MiB**. Это короткий debug run со снимками окна, четырьмя карточками и без растровых/многослойных cover assets; цифры не являются release baseline, оценкой большого каталога или результатом тестирования утечек. FPS/GPU time, iGPU и multi-monitor поведение не измерены. Файлы и summary сохранены только в TEMP (`editor-helper-analysis-ui-summary-20261124.json`), исходники/пользовательский профиль не изменялись.

Dev build также сообщает Slint deprecated viewport properties/layout warnings и MinGW `.rsrc merge failure: multiple non-default manifests`. Сборка и этот UI smoke прошли, но effective embedded manifest и его DPI поведение отдельно не извлекались/не проверялись; предупреждение нельзя объявлять безвредным либо доказанной поломкой нескольких мониторов.

`eh-app` имеет feature `ui-script`, `src/uiscript.rs`, `snapshot.rs`, `src/perf.rs`; сценарии находятся в `rust/tools/demo/` (motion, covers, avatar, import, requirements, uninstall), `tools/demo/snap.ps1` задаёт стенд. Существуют сценарные метрики и self-snapshot, но их наличие не равно свежему успешному UI test run. Часть flows затрагивает установку/авторизацию и требует изолированного test profile/API.

Безопасная будущая проверка: отдельный `EDITORHELPER_USER_DATA`, локальный каталог/API fixtures, `EH_NO_ACTIVATE`, явно заданная позиция окна, UI-script без команд реальных установок; сравнить 100/150/200% DPI, перенос между разными Hz/DPI, active/inactive/minimized/resize, effects on/off и software renderer. Измерять working set, CPU, frame intervals и render time отдельно; Windows notifications/UAC проверять отдельным контролируемым сценарием. Настоящие installer executables и production endpoints не нужны для этой серии.
