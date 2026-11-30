# Открытые ключи, вшитые в клиенты, должны совпадать с ключами из репозитория:
#  - ключ подписи релизов: C#-клиент (Services/UpdateTrust.cs) и Rust
#    (eh-shared/src/update_signature.rs) против Release/update-signing-public.pem;
#  - ключ политики обновлений (глобальный откат): eh-shared/src/update_policy.rs против
#    rust/keys/update-policy-public.pem.
# Иначе релиз или политика будут подписаны одним ключом, а клиент проверять другим.

$ErrorActionPreference = 'Stop'
$root = Join-Path $PSScriptRoot '..'

function Body($text) {
    ($text -split "`n" | Where-Object { $_.Trim() -match '^[A-Za-z0-9+/=]{20,}$' } | ForEach-Object { $_.Trim() }) -join ''
}
function Read($rel) { Get-Content (Join-Path $root $rel) -Raw -Encoding UTF8 }

$release = Body (Read 'Editor Helper Client\Release\update-signing-public.pem')
$checks = @(
    @{ Name = 'C# client release key'; File = 'Editor Helper Client\Services\UpdateTrust.cs'; Expected = $release },
    @{ Name = 'Rust release key'; File = 'rust\crates\eh-shared\src\update_signature.rs'; Expected = $release; Const = 'TRUSTED_UPDATE_KEYS' },
    @{ Name = 'Rust repository copy of release key'; File = 'rust\keys\update-signing-public.pem'; Expected = $release },
    @{ Name = 'Rust policy key'; File = 'rust\crates\eh-shared\src\update_policy.rs'; Expected = (Body (Read 'rust\keys\update-policy-public.pem')); Const = 'TRUSTED_POLICY_KEYS' }
)
foreach ($c in $checks) {
    $text = Read $c.File
    if ($c.Const) {
        # Только тело константы: тестовые ключи ниже по файлу не считаются
        $start = $text.IndexOf("pub const $($c.Const)")
        if ($start -lt 0) { throw "$($c.File): нет константы $($c.Const)" }
        $text = $text.Substring($start, $text.IndexOf('"];', $start) - $start)
    }
    if ((Body $text) -ne $c.Expected) { throw "$($c.Name) in $($c.File) does not match the repository public key" }
    Write-Host "$($c.Name): ok"
}
