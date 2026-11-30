using System.Security.Cryptography;
using EditorHelper.Shared;

// Использование:
//   UpdateSigner keygen <private.pem> <public.pem>
//   UpdateSigner sign   --file <installer.exe> --version <1.2.3> --out <installer.exe.sig> [--key <private.pem>]
//   UpdateSigner verify --file <installer.exe> --version <1.2.3> --sig <installer.exe.sig> --pub <public.pem>
//
// Приватный ключ для sign берётся из --key либо из переменной окружения
// EH_UPDATE_SIGNING_KEY (содержимое PEM) — так CI не пишет секрет на диск.
// Коды выхода: 0 — успех, 1 — ошибка использования/данных, 2 — подпись неверна.

return Run(args);

static int Run(string[] args)
{
    try
    {
        if (args.Length == 0) return Usage();

        switch (args[0])
        {
            case "keygen":
                return KeyGen(args);
            case "sign":
                return Sign(ParseOptions(args));
            case "verify":
                return Verify(ParseOptions(args));
            default:
                return Usage();
        }
    }
    catch (Exception ex) when (ex is IOException or CryptographicException or ArgumentException or UnauthorizedAccessException)
    {
        Console.Error.WriteLine("Ошибка: " + ex.Message);
        return 1;
    }
}

static int KeyGen(string[] args)
{
    if (args.Length != 3) return Usage();
    var privatePath = args[1];
    var publicPath = args[2];
    if (File.Exists(privatePath) || File.Exists(publicPath))
    {
        Console.Error.WriteLine("Файлы ключей уже существуют — не перезаписываю. Удалите их вручную, если ключ действительно нужно заменить.");
        return 1;
    }

    using var key = UpdateSignature.GenerateKey();
    File.WriteAllText(privatePath, key.ExportPkcs8PrivateKeyPem());
    File.WriteAllText(publicPath, key.ExportSubjectPublicKeyInfoPem());
    Console.WriteLine("Приватный ключ: " + privatePath + "  (СЕКРЕТ: только в секреты CI, не в репозиторий)");
    Console.WriteLine("Публичный ключ: " + publicPath + "  (вшивается в клиент: Services/UpdateTrust.cs)");
    return 0;
}

static int Sign(Dictionary<string, string> o)
{
    if (!o.TryGetValue("file", out var file) || !o.TryGetValue("version", out var version) || !o.TryGetValue("out", out var outPath))
        return Usage();

    var pem = o.TryGetValue("key", out var keyPath)
        ? File.ReadAllText(keyPath)
        : Environment.GetEnvironmentVariable("EH_UPDATE_SIGNING_KEY");
    if (string.IsNullOrWhiteSpace(pem))
    {
        Console.Error.WriteLine("Нет приватного ключа: укажите --key или переменную EH_UPDATE_SIGNING_KEY.");
        return 1;
    }
    if (SemVer.TryParse(version) == null)
    {
        Console.Error.WriteLine($"Версия \"{version}\" не разбирается как SemVer.");
        return 1;
    }

    using var key = ECDsa.Create();
    key.ImportFromPem(pem);

    var sha = HashFile(file);
    var signature = UpdateSignature.Sign(key, version, sha, Path.GetFileName(file));
    File.WriteAllText(outPath, signature + "\n");

    // Самопроверка до выхода: подпись, которую не проходит собственный публичный ключ, не публикуется
    var selfPem = key.ExportSubjectPublicKeyInfoPem();
    if (UpdateSignature.Verify(new[] { selfPem }, signature, version, sha, Path.GetFileName(file)) != UpdateSignature.Result.Valid)
    {
        File.Delete(outPath);
        Console.Error.WriteLine("Самопроверка подписи не прошла.");
        return 1;
    }

    Console.WriteLine($"Подписано: {Path.GetFileName(file)} v{version}  sha256={sha}");
    return 0;
}

static int Verify(Dictionary<string, string> o)
{
    if (!o.TryGetValue("file", out var file) || !o.TryGetValue("version", out var version) ||
        !o.TryGetValue("sig", out var sigPath) || !o.TryGetValue("pub", out var pubPath))
        return Usage();

    var result = UpdateSignature.Verify(
        new[] { File.ReadAllText(pubPath) },
        File.ReadAllText(sigPath), version, HashFile(file), Path.GetFileName(file));

    Console.WriteLine(result);
    return result == UpdateSignature.Result.Valid ? 0 : 2;
}

static string HashFile(string path)
{
    using var stream = File.OpenRead(path);
    return Convert.ToHexString(SHA256.HashData(stream)).ToLowerInvariant();
}

static Dictionary<string, string> ParseOptions(string[] args)
{
    var options = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
    for (var i = 1; i < args.Length - 1; i += 2)
    {
        if (!args[i].StartsWith("--")) throw new ArgumentException($"Неожиданный аргумент {args[i]}");
        options[args[i][2..]] = args[i + 1];
    }
    return options;
}

static int Usage()
{
    Console.Error.WriteLine("UpdateSigner keygen <private.pem> <public.pem>");
    Console.Error.WriteLine("UpdateSigner sign   --file <exe> --version <ver> --out <sig> [--key <private.pem>]");
    Console.Error.WriteLine("UpdateSigner verify --file <exe> --version <ver> --sig <sig> --pub <public.pem>");
    return 1;
}
