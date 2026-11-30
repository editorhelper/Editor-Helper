using System.IO;
using EditorHelper.Shared;
using SharpCompress.Archives;
using SharpCompress.Common;
using SharpCompress.Readers;

namespace EditorHelper.Services.Install;

public sealed record ExtractProgress(string ArchiveName, int ArchiveIndex, int ArchiveCount, long Bytes, long TotalBytes);

public sealed class ArchiveException : Exception
{
    public ArchiveException(string message, Exception? inner = null) : base(message, inner) { }
}

/// <summary>
/// Распаковка RAR (включая многотомные), ZIP и 7z через SharpCompress, без внешних программ.
/// Многотомный набор открывается целиком, начиная с первого тома: остальные тома
/// подхватываются библиотекой, каждая часть отдельно не распаковывается и файлы не склеиваются.
/// Записи с путями за пределы папки («..», абсолютные пути, диски) и символические ссылки
/// отклоняются. Повреждённые данные ловит проверка CRC самой библиотеки.
/// </summary>
internal static class ArchiveExtractor
{
    /// <summary>Распаковывает набор томов в папку. Тома — в порядке планировщика, первый — первым.</summary>
    public static void Extract(ArchiveSet set, string downloadFolder, string destination,
        int archiveIndex, int archiveCount, IProgress<ExtractProgress>? progress, CancellationToken ct)
    {
        var volumes = OrderVolumes(set).Select(v => new FileInfo(Path.Combine(downloadFolder, PackageDownloader.SafeName(v)))).ToList();
        var absent = volumes.Where(v => !v.Exists).Select(v => v.Name).ToList();
        if (absent.Count > 0) throw new ArchiveException("Не хватает частей архива: " + string.Join(", ", absent));

        IArchive archive;
        try
        {
            archive = volumes.Count == 1
                ? ArchiveFactory.OpenArchive(volumes[0], new ReaderOptions { LeaveStreamOpen = false })
                : ArchiveFactory.OpenArchive(volumes, new ReaderOptions { LeaveStreamOpen = false });
        }
        catch (Exception ex) when (ex is not OperationCanceledException)
        {
            throw new ArchiveException($"Архив «{set.FirstVolume}» не открывается: файл повреждён или это не архив.", ex);
        }

        using (archive)
        {
            try
            {
                if (archive.IsEncrypted || archive.Entries.Any(e => e.IsEncrypted))
                    throw new ArchiveException($"Архив «{set.FirstVolume}» защищён паролем: такие архивы не поддерживаются.");
                if (set.IsMultiVolume && !archive.IsComplete)
                    throw new ArchiveException($"Многотомный архив «{set.BaseName}» неполный: не хватает томов.");
            }
            catch (ArchiveException) { throw; }
            catch (Exception ex) when (ex is not OperationCanceledException)
            {
                throw new ArchiveException($"Архив «{set.FirstVolume}» повреждён: оглавление не читается.", ex);
            }

            var total = SafeTotal(archive);
            DiskSpace.Require(destination, total, "распаковки");

            var root = Path.GetFullPath(destination);
            Directory.CreateDirectory(root);
            var rootWithSlash = root.EndsWith(Path.DirectorySeparatorChar) ? root : root + Path.DirectorySeparatorChar;

            long done = 0;
            var buffer = new byte[1024 * 1024];
            try
            {
                // Пути проверяются до записи первого байта: опасный архив не оставит на диске ничего
                foreach (var entry in archive.Entries)
                {
                    if (entry.IsDirectory) continue;
                    if (!string.IsNullOrEmpty(entry.LinkTarget))
                        throw new ArchiveException($"В архиве ссылка «{entry.Key}» → «{entry.LinkTarget}»: такие архивы небезопасны и не распаковываются.");
                    if (SafeTarget(rootWithSlash, entry.Key) == null)
                        throw new ArchiveException($"В архиве файл с опасным путём «{entry.Key}»: распаковка остановлена.");
                }

                void Write(IEntry entry, Func<Stream> open)
                {
                    ct.ThrowIfCancellationRequested();
                    if (entry.IsDirectory) return;
                    var target = SafeTarget(rootWithSlash, entry.Key)
                                 ?? throw new ArchiveException($"В архиве файл с опасным путём «{entry.Key}»: распаковка остановлена.");
                    Directory.CreateDirectory(Path.GetDirectoryName(target)!);

                    using (var input = open())
                    using (var output = new FileStream(target, FileMode.Create, FileAccess.Write, FileShare.None, buffer.Length))
                    {
                        int read;
                        while ((read = input.Read(buffer, 0, buffer.Length)) > 0)
                        {
                            ct.ThrowIfCancellationRequested();
                            output.Write(buffer, 0, read);
                            done += read;
                            progress?.Report(new ExtractProgress(set.FirstVolume, archiveIndex, archiveCount, done, total));
                        }
                    }
                    if (entry.LastModifiedTime is { } modified)
                        try { File.SetLastWriteTime(target, modified); } catch { }
                }

                if (archive.IsSolid || archive.Type == ArchiveType.SevenZip)
                {
                    // Solid и 7z читаются только подряд: иначе каждая запись распаковывала бы всё заново
                    using var reader = archive.ExtractAllEntries();
                    while (reader.MoveToNextEntry())
                        Write(reader.Entry, reader.OpenEntryStream);
                }
                else
                {
                    foreach (var entry in archive.Entries)
                        Write(entry, entry.OpenEntryStream);
                }
            }
            catch (ArchiveException) { throw; }
            catch (OperationCanceledException) { throw; }
            catch (IOException ex) when (IsDiskFull(ex))
            {
                throw new ArchiveException("На диске закончилось место во время распаковки.", ex);
            }
            catch (Exception ex)
            {
                throw new ArchiveException($"Архив «{set.FirstVolume}» повреждён (ошибка данных при распаковке): скачайте его заново.", ex);
            }
        }
    }

    /// <summary>Тома в порядке чтения: первый том, затем остальные по номеру.</summary>
    private static IEnumerable<string> OrderVolumes(ArchiveSet set) =>
        new[] { set.FirstVolume }.Concat(set.Volumes.Where(v => !string.Equals(v, set.FirstVolume, StringComparison.OrdinalIgnoreCase)));

    private static long SafeTotal(IArchive archive)
    {
        try { return archive.TotalUncompressedSize; } catch { return 0; }
    }

    /// <summary>
    /// Полный путь записи внутри папки или null, если запись пытается выйти наружу:
    /// «..», абсолютные пути, диски, UNC, зарезервированные имена Windows.
    /// </summary>
    internal static string? SafeTarget(string rootWithSlash, string? key)
    {
        if (string.IsNullOrWhiteSpace(key)) return null;
        var normalized = key.Replace('\\', '/');
        if (normalized.StartsWith("/") || normalized.Contains(':')) return null;
        var parts = normalized.Split('/', StringSplitOptions.RemoveEmptyEntries);
        if (parts.Length == 0 || parts.Any(p => p is "." or ".." || IsReserved(p))) return null;

        var full = Path.GetFullPath(Path.Combine(rootWithSlash, Path.Combine(parts)));
        return full.StartsWith(rootWithSlash, StringComparison.OrdinalIgnoreCase) ? full : null;
    }

    private static bool IsReserved(string part)
    {
        var name = part.Split('.')[0].TrimEnd(' ').ToUpperInvariant();
        return name is "CON" or "PRN" or "AUX" or "NUL" ||
               (name.Length == 4 && (name.StartsWith("COM") || name.StartsWith("LPT")) && char.IsDigit(name[3]));
    }

    private static bool IsDiskFull(IOException ex) => (ex.HResult & 0xFFFF) is 0x27 or 0x70;
}
