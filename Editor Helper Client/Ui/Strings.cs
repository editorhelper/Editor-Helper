namespace EditorHelper.Ui;

/// <summary>
/// Локализация интерфейса: английский и русский. Одна точка для всех
/// строк — страницы тянут текст через L(key), срабатывает при смене языка
/// после перезагрузки страниц. Ключи — читаемые английские фразы:
/// L("Settings") возвращает переведённое значение или сам ключ.
/// </summary>
public static class Strings
{
    private static Dictionary<string, string> _table = new();
    private static readonly Dictionary<string, string> English = new();
    private static readonly Dictionary<string, string> Russian = new()
    {
        // Навигация и общий каркас
        ["Home"] = "Главная",
        ["Scripts"] = "Скрипты",
        ["Plugins"] = "Плагины",
        ["Programs"] = "Программы",
        ["All"] = "Всё",
        ["Every resource in the catalog"] = "Все ресурсы каталога",
        ["The catalog is empty"] = "Каталог пока пуст",
        ["Search by name"] = "Поиск по названию",
        ["Resources: {0}"] = "Ресурсов: {0}",
        ["Found: {0} of {1}"] = "Найдено: {0} из {1}",
        ["Show more"] = "Показать ещё",
        ["Cut"] = "Вырезать",
        ["Copy"] = "Копировать",
        ["Paste"] = "Вставить",
        ["Select all"] = "Выделить всё",
        ["My Library"] = "Моя библиотека",
        ["Downloads"] = "Загрузки",
        ["Admin Panel"] = "Админ-панель",
        ["Settings"] = "Настройки",
        ["Clear search"] = "Очистить поиск",
        ["Minimize"] = "Свернуть",
        ["Maximize"] = "Развернуть",
        ["Close"] = "Закрыть",
        ["Ready"] = "Готово",
        ["Sign in"] = "Войти",
        ["Sign in with Telegram"] = "Войти через Telegram",
        ["LIBRARY"] = "БИБЛИОТЕКА",
        ["WORKSPACE"] = "РАБОЧЕЕ ПРОСТРАНСТВО",
        ["Installed version"] = "Установленная версия",

        // Домашняя страница
        ["PREMIUM COSMIC WORKSPACE"] = "ПРЕМИАЛЬНОЕ КОСМИЧЕСКОЕ РАБОЧЕЕ МЕСТО",
        ["Your creative universe."] = "Ваша творческая вселенная.",
        ["Everything you need to create something extraordinary."] = "Всё, что нужно, чтобы создать нечто особенное.",
        ["Continue Creating"] = "Продолжить творить",
        ["Quick Access"] = "Быстрый доступ",
        ["Recently Added"] = "Недавно добавленные",
        ["Nothing here yet"] = "Здесь пока пусто",
        ["New resources will appear in this section"] = "Новые ресурсы появятся в этом разделе",

        // Разделы
        ["Browse scripts"] = "Просмотр скриптов",
        ["Browse plugins"] = "Просмотр плагинов",
        ["Browse programs"] = "Просмотр программ",
        ["No scripts yet"] = "Скриптов пока нет",
        ["No plugins yet"] = "Плагинов пока нет",
        ["No programs yet"] = "Программ пока нет",
        ["This section fills up as resources are added to the catalog"] = "Раздел наполнится, когда в каталоге появятся ресурсы",
        ["Resources you have downloaded"] = "Загруженные вами ресурсы",
        ["No downloads yet"] = "Загрузок пока нет",
        ["Downloaded resources will appear here"] = "Загруженные ресурсы появятся здесь",
        ["Everything you saved and downloaded"] = "Всё сохранённое и загруженное",
        ["Your library is empty"] = "Библиотека пуста",
        ["Save resources with the heart button or download them — they will collect here"] = "Сохраняйте ресурсы кнопкой-сердечком или скачивайте — они соберутся здесь",
        ["Saved"] = "Сохранённые",
        ["Downloaded"] = "Загруженные",

        // Настройки
        ["Configure Editor Helper"] = "Настройка Editor Helper",
        ["Language"] = "Язык",
        ["English"] = "English",
        ["Russian"] = "Русский",
        ["Download Location"] = "Папка загрузок",
        ["Choose Folder"] = "Выбрать папку",
        ["Change Folder"] = "Сменить папку",
        ["Currently downloading to:"] = "Файлы скачиваются в:",
        ["Updates"] = "Обновления",
        ["About"] = "О программе",
        ["Check for updates"] = "Проверить обновления",
        ["Update now"] = "Обновить сейчас",
        ["Update Available!"] = "Доступно обновление!",
        ["A new version of Editor Helper is out."] = "Вышла новая версия Editor Helper.",
        ["Current version: "] = "Текущая версия: ",
        ["New version: "] = "Новая версия: ",
        ["What's new"] = "Что нового",
        ["Cancel"] = "Отмена",
        ["Create card"] = "Создать карточку",
        ["Downloads page"] = "Страница загрузок",

        // Каталог и статусы
        ["Catalog unavailable"] = "Каталог недоступен",
        ["Cannot load the catalog"] = "Не удалось загрузить каталог",
        ["Something went wrong"] = "Что-то пошло не так",
        ["Loading catalog…"] = "Загрузка каталога…",

        // Карточка ресурса
        ["File Name"] = "Имя файла",
        ["File Size"] = "Размер файла",
        ["Category"] = "Категория",
        ["Supported Versions"] = "Поддерживаемые версии",
        ["Installation"] = "Установка",
        ["Published"] = "Опубликовано",
        ["Updated"] = "Обновлено",
        ["License"] = "Лицензия",
        ["Free"] = "Бесплатно",
        ["Paid"] = "Платно",
        ["Checksum"] = "Контрольная сумма",
        ["Downloaded"] = "Скачано",
        ["Download"] = "Скачать",
        ["Install"] = "Установить",
        ["Cancel"] = "Отмена",
        ["Create card"] = "Создать карточку",
        ["Copy instructions"] = "Скопировать инструкции",
        ["Copy to a folder you choose"] = "Копирование в выбранную папку",
        ["Automatic script installation"] = "Автоматическая установка скрипта",
        ["Runs a separate installer"] = "Запускает отдельный установщик",
        ["Extension manager"] = "Менеджер расширений",
        ["Manual installation"] = "Ручная установка",
        ["Downloaded and checksum verified"] = "Скачано, контрольная сумма проверена",
        ["Download canceled"] = "Загрузка отменена",

        // Поиск
        ["Search results for “{0}”"] = "Результаты поиска «{0}»",
        ["Press Esc to clear"] = "Esc — очистить поиск",
        ["No resources found"] = "Ничего не найдено",
        ["Nothing matches “{0}”"] = "По запросу «{0}» ничего не найдено",
        ["Search failed"] = "Поиск не выполнен",
        ["Browse catalog"] = "Открыть каталог",

        // Обновления (страница Settings)
        ["Updates are checked through the catalog server. Sign in to check and install updates."] = "Обновления проверяются через сервер каталога. Войдите в аккаунт, чтобы проверять и устанавливать обновления.",
        ["Current version: {0}"] = "Текущая версия: {0}",
        ["No check has been run in this session."] = "Проверка не выполнялась в этом сеансе.",
        ["Access is granted by the server administrator"] = "Доступ выдаётся администратором сервера",
        ["Beta channel is closed: access is granted by the administrator."] = "Бета-канал закрыт: доступ выдаёт администратор.",
        ["What's new"] = "Что нового",
        ["Open release page"] = "Открыть страницу релиза",
        ["Downloading update…"] = "Загрузка обновления…",
        ["Check for updates"] = "Проверить обновления",
        ["Update now"] = "Обновить сейчас",
        ["Return to the stable version"] = "Вернуться на стабильную версию",
        ["Checking for updates…"] = "Проверяем обновления…",
        ["Could not check for updates: "] = "Не удалось проверить обновления: ",
        ["Beta channel is on: access granted by the administrator."] = "Бета-канал включён: доступ выдан администратором.",
        ["Version {0} is available"] = "Доступна версия {0}",
        ["No release notes attached to this release."] = "Описание изменений не приложено к этому релизу.",
        ["Beta access revoked. Stable version {0} is available — {1} (beta) is installed."] = "Бета-доступ отозван. Доступна стабильная версия {0} — установлена {1} (бета).",
        ["Beta channel access revoked. Version {0} (beta) is installed. A newer stable version will be offered here once it ships."] = "Доступ к бета-каналу отозван. Установлена версия {0} (бета). Когда выйдет более новая стабильная версия, здесь появится предложение обновиться.",
        ["No updates — version {0} is current."] = "Обновлений нет — актуальна версия {0}.",
        ["(Beta channel is on.)"] = "(Бета-канал включён.)",
        ["Downloading… {0} of {1}"] = "Загрузка… {0} из {1}",
        ["Downloading… {0}"] = "Загрузка… {0}",
        ["Update downloaded and verified. Starting the installer…"] = "Обновление загружено и проверено. Запускаем установку…",
        ["Installing update {0}…"] = "Устанавливаем обновление {0}…",
        ["Download canceled."] = "Загрузка отменена.",
        ["Update download canceled"] = "Загрузка обновления отменена",
        ["Update rejected: file integrity not confirmed"] = "Обновление отклонено: целостность файла не подтверждена",
        ["Could not download the update: "] = "Не удалось загрузить обновление: ",
        ["Update error: "] = "Ошибка обновления: ",

        // Сообщения
        ["Catalog error"] = "Ошибка каталога",
        ["Interface language"] = "Язык интерфейса",
        ["Editor Helper works offline: the catalog, your library and settings are stored locally. The server connection is optional and adds account features when available."] =
            "Editor Helper работает автономно: каталог, библиотека и настройки хранятся локально. Подключение к серверу необязательно и добавляет функции аккаунта, когда доступно.",
        ["Effects enabled"] = "Эффекты включены",
        ["Effects disabled"] = "Эффекты выключены",
        ["Folder changed"] = "Папка изменена",
        ["Program installers"] = "Скачанные установщики",
        ["Installers are deleted after the program is installed, unfinished ones after 3 days."] =
            "Установщик удаляется, как только программа установлена. Если установка не завершилась, он хранится 3 дня, чтобы не качать заново, и удаляется сам.",
        ["Taking up: {0}"] = "Занимают: {0}",
        ["Nothing is stored"] = "Ничего не хранится",
        ["Delete now"] = "Удалить сейчас",
        ["Freed: {0}"] = "Освобождено: {0}",
        ["Could not access the selected folder"] = "Нет доступа к выбранной папке",
        ["Restart to apply the language"] = "Перезапустите, чтобы применить язык",
        ["Language changed"] = "Язык изменён",
    };

    /// <summary>Текущий язык: "en" или "ru". Меняется на старте по настройкам.</summary>
    public static string Language { get; private set; } = "en";

    public static void ApplyLanguage(string language)
    {
        Language = string.Equals(language, "ru", StringComparison.OrdinalIgnoreCase) ? "ru" : "en";
        _table = Language == "ru" ? Russian : English;
    }

    /// <summary>Перевод ключа: русская таблица при ru, иначе сам ключ.</summary>
    public static string L(string key) => _table.TryGetValue(key, out var value) ? value : key;

    /// <summary>Формат строки с аргументами: L("Loaded {0} resources", count).</summary>
    public static string L(string key, params object[] args) => string.Format(L(key), args);
}
