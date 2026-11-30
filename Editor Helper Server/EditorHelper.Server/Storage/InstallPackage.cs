namespace EditorHelper.Server.Storage;

/// <summary>
/// Установка программы или плагина из поста Telegram. Админ указывает ссылку на пост,
/// сервер один раз читает пост (все файлы альбома: один EXE, один RAR, части
/// многотомного RAR или несколько независимых архивов) и запоминает список файлов.
/// Клиент скачивает файлы по одному через сервер, сам распаковывает и запускает
/// установщик, а затем проверяет установку по правилам Detection.
/// Хранится в catalog.json вместе с карточкой, поэтому переживает перезапуск сервера.
/// </summary>
public class InstallPackage
{
    /// <summary>
    /// Короткий постоянный идентификатор пакета внутри карточки: по нему приложение
    /// скачивает файлы именно этой версии. Назначает сервер.
    /// </summary>
    public string Id { get; set; } = string.Empty;

    /// <summary>Версия программы в этом пакете, например 2020 или 17.0. Пусто — версия карточки.</summary>
    public string? Version { get; set; }

    /// <summary>Ссылка на пост: https://t.me/c/&lt;id&gt;/&lt;msg&gt; или https://t.me/&lt;канал&gt;/&lt;msg&gt;.</summary>
    public string PostUrl { get; set; } = string.Empty;

    /// <summary>"auto" — сценарий по файлам поста, "exe" — один установщик, "rar" — архив(ы).</summary>
    public string Mode { get; set; } = "auto";

    /// <summary>Путь установщика внутри архива, например Setup/setup.exe. Пусто — искать автоматически.</summary>
    public string? InstallerPath { get; set; }

    /// <summary>Как понять, что программа реально установлена.</summary>
    public InstallDetection Detection { get; set; } = new();

    /// <summary>Файлы поста в порядке сообщений. Заполняет сервер при проверке ссылки.</summary>
    public List<PackageFile> Files { get; set; } = new();

    public DateTime? ResolvedAt { get; set; }

    /// <summary>Последняя проблема чтения поста (нет доступа, пост удалён). Наружу не отдаётся.</summary>
    public string? LastError { get; set; }
}

/// <summary>Файл поста Telegram. Идентификаторы документа служебные и клиенту не отдаются.</summary>
public class PackageFile
{
    public string Name { get; set; } = string.Empty;
    public long SizeBytes { get; set; }

    /// <summary>Сообщение, в котором лежит файл (у альбома у каждого файла своё сообщение).</summary>
    public long MessageId { get; set; }

    public string? ChatId { get; set; }
    public long DocumentId { get; set; }
}

/// <summary>
/// Признаки установленной программы. Достаточно одного выполненного признака; пустые
/// не проверяются. Если ни одного не задано, карточка не может показать «Установлено».
/// </summary>
public class InstallDetection
{
    /// <summary>Главный EXE программы, можно с переменными окружения: %ProgramFiles%\App\app.exe.</summary>
    public string? ExePath { get; set; }

    /// <summary>Имя в «Установленных приложениях» (DisplayName в Uninstall), достаточно части имени.</summary>
    public string? UninstallName { get; set; }

    /// <summary>Ключ реестра, например HKLM\SOFTWARE\Vendor\App.</summary>
    public string? RegistryKey { get; set; }

    /// <summary>Значение внутри RegistryKey, которое должно существовать. Пусто — достаточно ключа.</summary>
    public string? RegistryValue { get; set; }

    /// <summary>Минимальная версия (DisplayVersion из Uninstall или версия файла ExePath).</summary>
    public string? MinVersion { get; set; }
}
