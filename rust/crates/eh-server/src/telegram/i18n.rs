//! Язык бота: русский (исходные строки в коде) и английский (таблица ниже).
//!
//! Строки пишутся в коде по-русски и оборачиваются в `tr(l, "...")`; для английского
//! берётся перевод из `EN`. Тест ниже проходит по bot.rs и releases.rs и не даёт
//! добавить строку без перевода. Служебные экраны владельца (/role, /beta, журнал)
//! остаются на русском.

use std::collections::HashMap;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Lang {
    #[default]
    Ru,
    En,
}

impl Lang {
    pub fn code(self) -> &'static str {
        match self {
            Lang::Ru => "ru",
            Lang::En => "en",
        }
    }

    pub fn parse(code: &str) -> Option<Lang> {
        match code.trim() {
            "ru" => Some(Lang::Ru),
            "en" => Some(Lang::En),
            _ => None,
        }
    }
}

/// Строка на языке `l`. Если перевода нет — русский текст (и предупреждение в журнал).
pub fn tr(l: Lang, ru: &'static str) -> &'static str {
    match l {
        Lang::Ru => ru,
        Lang::En => match table().get(ru) {
            Some(en) => en,
            None => {
                tracing::warn!("Bot: no English text for a message ({} chars)", ru.chars().count());
                ru
            }
        },
    }
}

/// `tr` с подстановкой {0}, {1}, …
pub fn trf(l: Lang, ru: &'static str, args: &[&str]) -> String {
    let mut s = tr(l, ru).to_string();
    for (i, a) in args.iter().enumerate() {
        s = s.replace(&format!("{{{i}}}"), a);
    }
    s
}

fn table() -> &'static HashMap<&'static str, &'static str> {
    static T: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    T.get_or_init(|| EN.iter().copied().collect())
}

const EN: &[(&str, &str)] = &[
    (crate::auth::access::RESTRICTED, "Your access to Editor Helper is restricted. Contact support to find out why"),
    ("Стабильный установщик пока недоступен", "The stable installer is not available yet"),
    ("владелец", "owner"),
    ("бета-тестер", "beta tester"),
    ("пользователь", "user"),
    ("не указано", "not specified"),
    ("Главное меню", "Main menu"),
    ("Техническая поддержка", "Technical support"),
    ("Мои устройства", "My devices"),
    ("Настройки и язык", "Settings and language"),
    ("Вход в Editor Helper, устройства и техническая поддержка.", "Editor Helper sign-in, devices and technical support."),
    (
        "Editor Helper — плагины, скрипты и программы для монтажа в одном приложении.\n\nЗдесь подтверждается вход в приложение, видно привязанное устройство и работает техническая поддержка.\n\nНажмите «Запустить», чтобы открыть меню.",
        "Editor Helper — plugins, scripts and programs for video editing in one app.\n\nHere you confirm sign-ins to the app, see your linked device and reach technical support.\n\nTap “Start” to open the menu.",
    ),
    ("Для отправки файла поддержке откройте прямой чат @editorhelper_support.", "To send a file to support, open a direct chat with @editorhelper_support."),
    (
        "Команда не распознана.\n\nДля входа откройте Editor Helper и нажмите «Продолжить через Telegram». Если что-то не работает — напишите в поддержку.",
        "Command not recognized.\n\nTo sign in, open Editor Helper and press “Continue with Telegram”. If something doesn't work, contact support.",
    ),
    ("Меню", "Menu"),
    ("Устройство", "Device"),
    ("Запрос действует", "Request valid for"),
    ("5 минут", "5 minutes"),
    ("Вход подтверждён", "Sign-in confirmed"),
    ("Можно вернуться в приложение", "You can go back to the app"),
    ("Editor Helper откроется сам, устройство привяжется автоматически.", "Editor Helper will open by itself and link the device automatically."),
    ("Если вход начали не вы — нажмите «Это не я»: вход отменится, сессии закроются.", "If it wasn't you, press “Not me”: the sign-in is canceled and sessions are closed."),
    ("Это не я", "Not me"),
    ("Вход в Editor Helper", "Sign in to Editor Helper"),
    ("Подтвердите вход", "Confirm sign-in"),
    ("Технические работы", "Maintenance"),
    ("Идут технические работы.", "Maintenance is in progress."),
    (
        "Editor Helper временно недоступен из-за технического обслуживания.

Мы работаем над улучшением стабильности и исправлением ошибок.

Приносим извинения за неудобства.",
        "Editor Helper is temporarily unavailable due to maintenance.

We are working on stability improvements and bug fixes.

We apologize for the inconvenience.",
    ),
    ("Подтвердите, что это вы", "Confirm it's you"),
    (
        "Нажимайте «Да, войти», только если вход начали вы сами. Если вы ничего не запускали — нажмите «Это не я».",
        "Press “Yes, sign in” only if you started the sign-in yourself. If you didn't start anything, press “Not me”.",
    ),
    ("Да, войти", "Yes, sign in"),
    ("другому компьютеру", "another computer"),
    ("Вход не выполнен", "Sign-in failed"),
    ("Это устройство", "This device"),
    ("Аккаунт привязан к", "Account linked to"),
    ("Аккаунт заблокирован", "Account blocked"),
    ("Вход невозможен. Если это ошибка — напишите в поддержку.", "Sign-in is not possible. If this is a mistake, contact support."),
    ("Запрос уже используется", "Request already in use"),
    (
        "Его открыл другой аккаунт Telegram. Нажмите «Продолжить через Telegram» в Editor Helper ещё раз.",
        "Another Telegram account opened it. Press “Continue with Telegram” in Editor Helper again.",
    ),
    ("Запрос входа не найден", "Sign-in request not found"),
    (
        "Он истёк или уже использован. Нажмите «Продолжить через Telegram» в Editor Helper ещё раз.",
        "It expired or was already used. Press “Continue with Telegram” in Editor Helper again.",
    ),
    (
        "Аккаунт работает на одном компьютере. Перешли на новый — напишите в поддержку @editorhelper_support и укажите ваш Telegram ID: <code>{0}</code>. Устройство отвяжут, после этого войдите снова.",
        "An account works on one computer. Moved to a new one? Write to support @editorhelper_support and include your Telegram ID: <code>{0}</code>. The device will be unlinked, then sign in again.",
    ),
    ("Если вход начали не вы, ничего не делайте.", "If you didn't start this sign-in, do nothing."),
    ("Подписка подтверждена.", "Subscription confirmed."),
    ("Подписаться на канал", "Subscribe to the channel"),
    ("Проверить подписку", "Check subscription"),
    ("Подписка не найдена.", "Subscription not found."),
    ("Не удалось проверить подписку.", "Couldn't check the subscription."),
    ("Нужна подписка на канал", "Channel subscription required"),
    ("Вход — для подписчиков канала", "Sign-in is for channel subscribers"),
    (
        "Чтобы войти, подпишитесь на канал Editor Helper, затем нажмите «Проверить подписку».",
        "To sign in, subscribe to the Editor Helper channel, then press “Check subscription”.",
    ),
    ("Не удалось проверить подписку", "Couldn't check the subscription"),
    ("Telegram сейчас не ответил. Нажмите «Проверить подписку» ещё раз чуть позже.", "Telegram didn't respond. Press “Check subscription” again a bit later."),
    ("Вход на новом компьютере", "Sign-in on a new computer"),
    ("Первый вход в этот аккаунт на этом устройстве", "First sign-in to this account on this device"),
    ("Кнопка недействительна.", "This button is not valid."),
    ("Вход подтверждён.", "Sign-in confirmed."),
    ("Вход отклонён.", "Sign-in declined."),
    ("Аккаунт заблокирован.", "Account blocked."),
    ("Запрос устарел. Нажмите «Продолжить через Telegram» в Editor Helper ещё раз.", "The request expired. Press “Continue with Telegram” in Editor Helper again."),
    ("Вход отменён.", "Sign-in canceled."),
    ("Кнопка устарела.", "This button is outdated."),
    ("Вход отменён", "Sign-in canceled"),
    ("Если захотите войти — нажмите «Продолжить через Telegram» в Editor Helper.", "When you want to sign in, press “Continue with Telegram” in Editor Helper."),
    ("Готово.", "Done."),
    ("Закрыто сессий", "Sessions closed"),
    ("отвязано", "unlinked"),
    ("Запрос", "Request"),
    ("уже не действовал", "was no longer valid"),
    ("Если кажется, что кто-то пытается войти в ваш аккаунт, напишите в поддержку.", "If you think someone is trying to sign in to your account, contact support."),
    ("Эта кнопка устарела. Нажмите «Продолжить через Telegram» в Editor Helper ещё раз.", "This button is outdated. Press “Continue with Telegram” in Editor Helper again."),
    ("Доступ запрещён.", "Access denied."),
    ("Данные обновлены.", "Updated."),
    ("Кнопка устарела или не принадлежит вам.", "This button is outdated or isn't yours."),
    ("Плагины, скрипты и программы для монтажа — в одном приложении", "Plugins, scripts and programs for video editing — in one app"),
    ("Скачайте", "Download"),
    ("установщик для Windows", "the Windows installer"),
    ("Войдите", "Sign in"),
    ("в приложении нажмите «Продолжить через Telegram», подтверждение придёт сюда", "press “Continue with Telegram” in the app, the confirmation arrives here"),
    ("Поддержка", "Support"),
    ("официальный аккаунт @editorhelper_support", "official account @editorhelper_support"),
    ("Пароль Telegram не нужен: вход подтверждается кнопкой в этом чате.", "No Telegram password needed: sign-in is confirmed with a button in this chat."),
    ("Скачать Editor Helper", "Download Editor Helper"),
    ("Как войти", "How to sign in"),
    ("Настройки", "Settings"),
    ("привязано", "linked"),
    ("не привязано", "not linked"),
    ("Аккаунт", "Account"),
    ("без имени", "no name"),
    ("Роль", "Role"),
    ("Выберите раздел.", "Choose a section."),
    ("Напишите напрямую @editorhelper_support", "Write directly to @editorhelper_support"),
    (
        "Чтобы перенести аккаунт на другой компьютер, укажите в сообщении свой Telegram ID — устройство отвяжут вручную.",
        "To move your account to another computer, include your Telegram ID in the message — the device will be unlinked manually.",
    ),
    ("Для Windows", "For Windows"),
    ("Установщик", "Installer"),
    ("кнопка «Скачать установщик» проверяет последний Stable, SHA-256 и подпись", "the “Download installer” button checks the latest Stable, its SHA-256 and signature"),
    ("Вход", "Sign-in"),
    ("после установки нажмите «Продолжить через Telegram» — подтверждение придёт в этот чат", "after installing, press “Continue with Telegram” — the confirmation arrives in this chat"),
    ("Безопасность", "Security"),
    (
        "без подтверждённого Stable бот не отправляет файл; на странице релизов остаются исторические версии",
        "without a verified Stable the bot sends no file; older versions stay on the releases page",
    ),
    ("Скачать установщик", "Download installer"),
    ("Открыть страницу загрузки", "Open the download page"),
    ("Канал Editor Helper", "Editor Helper channel"),
    ("Пароль Telegram не нужен", "No Telegram password needed"),
    ("Откройте Editor Helper и нажмите «Продолжить через Telegram».", "Open Editor Helper and press “Continue with Telegram”."),
    ("Telegram откроет этот чат — нажмите «Запустить».", "Telegram opens this chat — tap “Start”."),
    ("Если бот попросит — подпишитесь на канал.", "If the bot asks, subscribe to the channel."),
    ("Нажмите «Да, войти» — приложение продолжит само.", "Tap “Yes, sign in” — the app continues by itself."),
    ("Запрос входа действует 5 минут. Аккаунт работает на одном компьютере.", "A sign-in request is valid for 5 minutes. An account works on one computer."),
    ("Скачать", "Download"),
    ("Мой аккаунт", "My account"),
    ("Устройства", "Devices"),
    ("Пользователи", "Users"),
    ("Найти", "Find"),
    ("Журнал действий", "Activity log"),
    ("Обновить", "Refresh"),
    ("Отвязка устройства — через поддержку.", "Devices are unlinked through support."),
    ("Сменили компьютер? Отвяжите устройство кнопкой ниже и войдите с нового компьютера.", "New computer? Unlink the device with the button below and sign in from the new one."),
    ("Отвязать устройство", "Unlink device"),
    ("Аккаунт не найден", "Account not found"),
    ("Сначала войдите через Editor Helper — компьютер привяжется сам.", "Sign in through Editor Helper first — the computer links itself."),
    ("Войдите через Editor Helper — компьютер привяжется автоматически при первом входе.", "Sign in through Editor Helper — the computer links automatically on the first sign-in."),
    ("К аккаунту привязан один компьютер", "One computer is linked to the account"),
    ("Привязано", "Linked"),
    ("Последний вход", "Last sign-in"),
    (
        "Сменили компьютер? Напишите в поддержку и укажите ваш Telegram ID — устройство отвяжут вручную, после этого войдите с нового компьютера.",
        "Changed computers? Write to support and include your Telegram ID — the device will be unlinked manually, then sign in from the new computer.",
    ),
    ("Написать в поддержку", "Contact support"),
    ("Имя", "Name"),
    ("Доп. роли", "Extra roles"),
    ("Бета-канал", "Beta channel"),
    ("открыт", "open"),
    ("закрыт", "closed"),
    ("С нами с", "Member since"),
    ("Статус: активен", "Status: active"),
    ("Язык", "Language"),
    ("Выберите язык — меню и сообщения бота сразу переключатся.", "Choose a language — the bot menu and messages switch right away."),
    ("Язык сохранён.", "Language saved."),
    ("Не удалось сохранить язык. Попробуйте ещё раз.", "Couldn't save the language. Try again."),
    ("Проверка установщика уже выполняется. Повторите чуть позже.", "The installer is already being checked. Try again a bit later."),
    (
        "Editor Helper {0} · Windows\nSHA-256: {1}\nПодпись издателя EHUPD1 проверена.",
        "Editor Helper {0} · Windows\nSHA-256: {1}\nPublisher signature EHUPD1 verified.",
    ),
    (
        "Telegram не принял документ или файл превышает лимит Bot API. Скачайте проверенный установщик из GitHub Releases.",
        "Telegram didn't accept the document or the file exceeds the Bot API limit. Download the verified installer from GitHub Releases.",
    ),
    ("Скачать установщик из GitHub", "Download the installer from GitHub"),
];
