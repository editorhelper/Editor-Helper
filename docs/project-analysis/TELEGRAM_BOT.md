# Telegram-бот Editor Helper

Анализ 2026-11-24, рабочая ревизия `2e979dc`. Действующий бот не перезапускался, тестовые сообщения настоящим пользователям не отправлялись. Ни один секрет не включён в документацию.

## Где находится и как запускается

Актуальная реализация — `rust/crates/eh-server/src/telegram/bot.rs::BotService`. `src/main.rs` создаёт её с общими IdentityStore/CatalogRepository/BotApi и запускает как Tokio task. Бот обращается к серверной логике напрямую, не делает HTTP-запросы к собственному API. Его deploy совпадает с deploy API-сервера; проблема или перезапуск процесса затрагивает обе части.

`BotService::run` при отсутствии token или `TELEGRAM_USE_POLLING=false` прекращает polling. Иначе `start_check` вызывает getMe/getChat/getChatMember и проверяет администраторские права в канале подписки. Ошибки старта повторяются с задержкой 5 секунд → до 300 секунд. После старта профиль/команды регистрируются в Telegram. getUpdates получает message/callback_query/channel_post, timeout до 20 секунд, до 100 updates; обработка последовательная. Это long polling, не webhook architecture.

Legacy: `Editor Helper Telegram Bot/TelegramBotService.cs` — C# BackgroundService, компилируемый linked source в `EditorHelper.Server.csproj`. Это не дополнительный самостоятельно развёртываемый сервис. Старая версия имеет `PollingGate`, но не современную Rust-поддержку тикетов/анимированное оформление. В Rust не найден эквивалент межпроцессного gate: эксплуатационно требуется ровно один poller на token. Второй проверочный сервер обязан иметь `TELEGRAM_USE_POLLING=false`.

## Авторизация приложения

1. Windows-клиент вызывает `/api/v1/auth/telegram/start` со своим device ID и label. Сервер создаёт случайный 32-hex request ID, TTL 5 минут, SHA-256 устройства и IP запроса.
2. Пользователь открывает deep link `/start <requestId>`. `handle_login_deep_link` проверяет формат; `continue_login` проверяет подписку и вызывает `IdentityStore::begin_telegram_confirmation`.
3. В обычном случае бот показывает подтверждение входа. Чужая уже существующая привязка получает отказ. Для первой привязки Owner/beta/custom-role privileged account используется выбор числа, видимого в окне приложения. Ошибка выбора закрывает challenge: одна попытка.
4. Callback повторно проверяет пользователя, challenge, подписку и устройство. Поддельная callback_data сама по себе не выдаёт сессию.
5. Клиент опрашивает status с `X-Device-Id`, затем вызывает complete с device ID. `telegram_complete` заново проверяет подписку Bot API strict и вызывает `complete_telegram_auth`; SQLite-транзакция обеспечивает одноразовость и проверяет актуальную блокировку/привязку.
6. Ответ complete содержит opaque bearer; приложение хранит его отдельно. У бота нет собственной JWT-схемы.

`get_chat_member_strict` и `TgChatMember::has_active_membership` допускают member/administrator/creator, а restricted — только `is_member=true`. Ошибка Telegram означает unavailable, а не автоматический доступ. Если канал не настроен, subscription не требуется; это особенность configuration contract. Подписка после выдачи сессии не перепроверяется каждым authenticated API call, поэтому существующий bearer может жить до истечения/отзыва.

Приватность: `handle_update` отправляет группы только в support group handler. Вход, устройство, управление пользователями и их профили обрабатываются в личном чате. `handle_any_callback` маршрутизирует `s:`/`a:` в поддержку, прочие callbacks — в private menu handler. Есть отдельные redteam tests, подтверждающие игнорирование группового login/admin flow.

## Меню, команды и права

Публично зарегистрированы `/start`, `/support`, `/devices`, `/cancel`; `/help` открывает поддержку. Owner дополнительно видит `/staff`. Главные экраны: скачать приложение, как войти, устройства, поддержка; для известных пользователей — профиль и дополнительные административные действия.

Есть команды `/find`, `/userinfo`, `/role`, `/beta`; их обработчики и callbacks в `bot.rs` используют серверные `has_permission`, системный Owner и повторную проверку роли. Пользователь может посмотреть собственный профиль. `manage_users` разрешает просмотр чужих; управление beta/system role остаётся Owner. Пользовательские custom roles редактируются через соответствующие role commands. Они не равны support admin/agent.

`Tickets` — **не обращения поддержки**, а временные подтверждения опасных действий: 2 минуты, привязка к Telegram ID автора, одноразовое consume/cancel. После перезапуска подтверждение теряется, это безопасный отказ. Блокировка, отзыв сессий, смена beta и отвязка проходят повторную проверку сервера.

`show_my_devices`, `handle_my_device` показывают привязку и её даты. Подтверждённая отвязка удаляет devices row и отзывает bearer-сессии; лимит — не больше трёх попыток в час (`identity.rs::unbind_device`). Owner panic отзывает собственные сессии после отдельного callback; при входе Owner получает уведомление о месте/времени входа.

## Custom Emoji и Motion

`telegram/theme.rs::Theme` читает встроенный `emoji.json` либо `TELEGRAM_EMOJI_FILE`. Все ID должны состоять из цифр. `TELEGRAM_CUSTOM_EMOJI=auto|on|off` управляет адаптацией. HTML-текст использует tg-emoji, кнопки — icon_custom_emoji_id. В auto проверяется фактически возвращённое Telegram сообщение: если сущности/icon не сохранились или Telegram отклонил custom emoji, используются текстовые монохромные fallback-символы. Текст и кнопки имеют отдельное состояние.

Это анимация на стороне Telegram, не таймеры сервера. Исходники набора находятся в `rust/tools/telegram-emoji/motion`; готовые TGS/preview — ресурсы оформления, не обработчики. Права использования emoji зависят от Telegram; в этой сессии eligibility действующего token не проверялась. `escape` экранирует пользовательский HTML. `theme::screen` редактирует исходное сообщение через task-local ORIGIN, чтобы переходы не создавали поток новых меню.

## Поддержка — реальная реализация

`telegram/support/mod.rs::Support` + `support/store.rs::SupportStore` + `support/faq.rs`, отдельная SQLite `support.db`. Состояние режима пользователя сохраняется в `user_state`; `/start` очищает незавершённый режим, `/cancel` выходит из него. Вне выбранного режима/ответа на поддержку произвольные сообщения не превращаются в тикеты. Deep link `sup_<token>` переносит согласованную диагностику приложения; token одноразовый, привязан к Telegram ID, срок 30 минут. API принимает известные поля, ограничивает размер и скрывает похожие на секреты значения.

Категории: auth/download/install/plugin/subscription/app/other. Номера начинаются с 1001. Дополнения отправляются в текущий тикет, replies сопоставляются по src/dst message mappings. Статусы: new/in_progress/waiting/waiting_user/resolved/closed. В группе создаётся отдельная forum topic на обращение с управляющей карточкой. Когда группа не задана, бот отправляет владельцу личные сообщения, и владелец отвечает reply; этот fallback действительно реализован в `on_private_message`, а не только описан в комментарии.

Текст, фото, документы, видео/animation/voice/audio/video_note классифицируются и сохраняются как метаданные/Telegram file_id. Документы >50 MiB и известные executable extensions отклоняются. Это фильтр по имени, не антивирус и не запрет опасного содержимого внутри архивов. Файлы не скачиваются и не запускаются на сервере для работы поддержки: Bot API copyMessage пересылает копии.

Права: Owner берётся из конфигурации, support admin/agent — из `staff`. Нахождение в группе не даёт полномочий. Агент отвечает на свободные или свои обращения, admin/owner — на все. Пользовательский callback обязательно проверяет `chat.id == from.id` и владение ticket. Staff callback проверяет role, группу и назначение. Команда `/staff` доступна только Owner.

В теме `/take`, `/resolve`, `/close`, `/reopen` управляют обращением. `//текст` или `/note` сохраняется внутренней заметкой и пользователю не отправляется. Обычный ответ идёт пользователю, получает src/dst map, delivery state и audit. Внутренняя заметка разрешена сотруднику без проверки `can_handle`, которая применяется к ответу: это отдельное текущее поведение, а не доказательство обхода доступа к чужим данным.

Защита от спама: максимум 3 открытых обращения, cooldown 60 секунд, token bucket 15 сообщений с пополнением раз в 4 секунды, подавление повторяющегося текста за 30 секунд, временные bans. Для очистки flow cache есть retain при превышении 10 000 записей.

Housekeeping каждые 5 минут: создание недостающих тем, повтор до 10 попыток для недоставленных **сообщений пользователя сотрудникам**, напоминание об ожидании (по умолчанию 12 часов), ежедневная очистка старых закрытых обращений (по умолчанию 180 дней). Стираются тексты/file references/diagnostics, номера и даты остаются. Копии сообщений в Telegram при этом не удаляются.

## Discovery и связь с импортом

`handle_channel_post` замечает файл только настроенного subscription channel и добавляет/обновляет `discovered.json`. Posts файлового канала отдельно будят autoimport callback. Сами архивы/версии читает `MtprotoPostStore` через bot sign-in и API ID/hash; Bot API нужен для меню и событий. `discovered.last_update_id` хранит polling cursor. При отсутствии telegram_channel load_offset возвращает 0 и сохранение offset отключено; после рестарта возможны повторные pending updates. Это не второй bot handler, а контракт cursor storage.

## Подтверждённые ограничения

- Staff answer при временном отказе send/copy сохраняется с failed/attempts, но `housekeeping` выбирает только `direction='user'`. Автоматической повторной доставки ответа сотрудника пользователю нет; требуется ручной повтор. Доказательство: `staff_message`, `SupportStore::undelivered_user_messages` и `housekeeping`.
- Создание тикета, изменение `user_state` и добавление первого сообщения — разные транзакции. Сбой между ними может оставить пустое обращение. UNIQUE `(src_chat, src_message)` делает успешное добавление сообщения идемпотентным, но не превращает весь workflow в атомарный.
- При перезапуске на C# fallback исчезает функциональность Rust support/emoji, хотя базы останутся на диске. Тест C#↔Rust catalog/auth не доказывает сохранение всех bot features.
- Нет Rust межпроцессного polling lock. Одновременный запуск двух серверов с token способен отбирать updates; обычные 409 retries не решают архитектуру active-active.
- Общий polling последователен; сетевые вызовы/SQLite blocking в одном обработчике задерживают следующие login/support updates. Нагрузочного подтверждения предела нет.
- Временные `Tickets` чистятся только consume/cancel; expired ticket не удаляется при отказе try_consume. При долгой жизни процесса старые confirmations могут накапливаться. `flows` поддержки имеет отдельную очистку, её нельзя распространять на Tickets.

## Прочитанные проверки

`tests/support.rs`: создание темы/дополнения, staff reply и internal notes, поддельные callbacks/roles, close/reopen, antispam, blocked user, restart/duplicate updates, start/cancel, private owner fallback, diagnostics, emoji fallback, retries/reminder. Unit tests store проверяют persistence, idempotence, retention; `tests/api.rs` — Telegram/device login и group privacy. C# suite содержит отдельные BotLoginTests/SubscriptionTests/LoginTests.

Здесь не заявляется, что реальный Telegram протестирован в этой сессии: все безопасные suites должны использовать fake API и временные БД. Не запускать tool scripts создания/публикации emoji и opt-in real Telegram branch без отдельного задания.
