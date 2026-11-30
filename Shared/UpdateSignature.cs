using System.Security.Cryptography;
using System.Text;

namespace EditorHelper.Shared;

/// <summary>
/// Подпись установщика обновления (ECDSA P-256 / SHA-256).
///
/// Контрольная сумма из того же канала, что и сам файл, защищает только от
/// порчи при передаче: тот, кто подменит установщик, подменит и сумму. Подпись
/// закрывает этот пробел — приватный ключ живёт только в секретах CI, а
/// публичный вшит в клиент.
///
/// Подписывается не «голый» файл, а сообщение
/// <c>EHUPD1\n&lt;версия&gt;\n&lt;sha256 файла&gt;\n&lt;имя файла&gt;</c>. Так подпись привязана
/// к версии: нельзя выдать старый подписанный установщик за новую версию
/// (откат на уязвимую сборку) или переименовать файл. Исходник подключается
/// и в клиент, и в утилиту подписи, поэтому формат у них не расходится.
/// </summary>
public static class UpdateSignature
{
    public const string Scheme = "EHUPD1";

    /// <summary>Подпись P1363: r||s по 32 байта, 64 байта; в файле хранится как base64.</summary>
    public const int SignatureBytes = 64;

    public static byte[] BuildMessage(string version, string sha256Hex, string fileName)
    {
        // Версия нормализуется: "v1.2.0" и "1.2.0" — одна и та же версия
        var normalized = SemVer.TryParse(version)?.ToString() ?? version.Trim();
        return Encoding.UTF8.GetBytes(
            $"{Scheme}\n{normalized}\n{sha256Hex.Trim().ToLowerInvariant()}\n{fileName}");
    }

    public static ECDsa GenerateKey() => ECDsa.Create(ECCurve.NamedCurves.nistP256);

    public static string Sign(ECDsa privateKey, string version, string sha256Hex, string fileName)
    {
        var signature = privateKey.SignData(
            BuildMessage(version, sha256Hex, fileName),
            HashAlgorithmName.SHA256,
            DSASignatureFormat.IeeeP1363FixedFieldConcatenation);
        return Convert.ToBase64String(signature);
    }

    public enum Result
    {
        Valid,
        /// <summary>Подпись не соответствует файлу/версии ни под одним из доверенных ключей.</summary>
        Invalid,
        /// <summary>Подпись отсутствует или не разбирается.</summary>
        Malformed,
        /// <summary>В клиент не вшито ни одного ключа — проверить нечем, обновление нельзя доверять.</summary>
        NoTrustedKeys
    }

    /// <summary>
    /// Проверяет подпись по списку доверенных ключей (PEM). Несколько ключей
    /// нужны для ротации: новый ключ добавляется до того, как старый выводится.
    /// </summary>
    public static Result Verify(
        IEnumerable<string> trustedPublicKeysPem,
        string signatureBase64, string version, string sha256Hex, string fileName)
    {
        var keys = trustedPublicKeysPem.Where(k => !string.IsNullOrWhiteSpace(k)).ToList();
        if (keys.Count == 0) return Result.NoTrustedKeys;

        byte[] signature;
        try { signature = Convert.FromBase64String((signatureBase64 ?? "").Trim()); }
        catch (FormatException) { return Result.Malformed; }
        if (signature.Length != SignatureBytes) return Result.Malformed;

        var message = BuildMessage(version, sha256Hex, fileName);

        foreach (var pem in keys)
        {
            try
            {
                using var key = ECDsa.Create();
                key.ImportFromPem(pem);
                if (key.VerifyData(message, signature, HashAlgorithmName.SHA256,
                        DSASignatureFormat.IeeeP1363FixedFieldConcatenation))
                    return Result.Valid;
            }
            catch (Exception ex) when (ex is CryptographicException or ArgumentException)
            {
                // Повреждённый ключ в списке не должен отменять проверку по остальным
            }
        }

        return Result.Invalid;
    }
}
