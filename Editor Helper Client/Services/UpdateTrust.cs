namespace EditorHelper.Services;

/// <summary>
/// Публичные ключи, которым клиент доверяет при проверке подписи обновлений.
/// Приватная часть лежит только в секретах CI (UPDATE_SIGNING_KEY).
/// Для ротации сначала добавляют новый ключ в список и выпускают релиз,
/// и только потом убирают старый.
/// </summary>
internal static class UpdateTrust
{
    public static readonly IReadOnlyList<string> PublicKeysPem = new[]
    {
        """
        -----BEGIN PUBLIC KEY-----
        MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAExRE9viOBharDKMvzZlv3sfJtwRsn
        TKdF+v1D+Y51YhR8PmUwzq/8VqCV02DNJnTlffA7rOmdjXMsvfndMmBMsQ==
        -----END PUBLIC KEY-----
        """
    };
}
