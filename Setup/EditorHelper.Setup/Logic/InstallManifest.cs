using System.IO;
using System.Security.Cryptography;
using System.Text.Json;

namespace EditorHelper.Setup.Logic;

public sealed class ManifestFile
{
    public string Path { get; set; } = "";
    public long Size { get; set; }
    public string Sha256 { get; set; } = "";
}

/// <summary>
/// Список файлов, которые установщик положил в папку приложения. По нему
/// обновление убирает файлы прошлой версии, которых в новой уже нет, а
/// деинсталлятор удаляет ровно то, что установлено, и не трогает чужие файлы.
/// Лежит в uninstall\install-manifest.json.
/// </summary>
public sealed class InstallManifest
{
    public const string FileName = "install-manifest.json";

    public string Version { get; set; } = "";
    public List<ManifestFile> Files { get; set; } = new();

    private static readonly JsonSerializerOptions JsonOptions = new() { WriteIndented = true };

    public static string PathFor(string installFolder) =>
        System.IO.Path.Combine(installFolder, "uninstall", FileName);

    public static InstallManifest? Load(string installFolder)
    {
        try
        {
            var path = PathFor(installFolder);
            if (!File.Exists(path)) return null;
            var manifest = JsonSerializer.Deserialize<InstallManifest>(File.ReadAllText(path), JsonOptions);
            if (manifest == null) return null;

            // Манифест лежит на диске пользователя: пути в нём не доверяем
            manifest.Files = manifest.Files.Where(f => PathSafe.IsSafeRelative(f.Path)).ToList();
            return manifest;
        }
        catch (Exception ex) when (ex is IOException or JsonException or UnauthorizedAccessException)
        {
            return null;
        }
    }

    public void Save(string installFolder)
    {
        var path = PathFor(installFolder);
        Directory.CreateDirectory(System.IO.Path.GetDirectoryName(path)!);
        var temp = path + ".tmp";
        File.WriteAllText(temp, JsonSerializer.Serialize(this, JsonOptions));
        File.Move(temp, path, overwrite: true);
    }

    /// <summary>Манифест по файлам папки: размер и SHA-256 каждого.</summary>
    public static InstallManifest Build(string folder, string version, Func<string, bool>? include = null)
    {
        var manifest = new InstallManifest { Version = version };
        foreach (var file in Directory.EnumerateFiles(folder, "*", SearchOption.AllDirectories))
        {
            var relative = PathSafe.Normalize(System.IO.Path.GetRelativePath(folder, file));
            if (include != null && !include(relative)) continue;

            using var stream = File.OpenRead(file);
            manifest.Files.Add(new ManifestFile
            {
                Path = relative,
                Size = stream.Length,
                Sha256 = Convert.ToHexString(SHA256.HashData(stream)).ToLowerInvariant()
            });
        }
        manifest.Files.Sort((a, b) => string.CompareOrdinal(a.Path, b.Path));
        return manifest;
    }
}
