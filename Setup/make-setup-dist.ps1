param(
    [Parameter(Mandatory = $true)][string]$SetupDir,
    [Parameter(Mandatory = $true)][string]$OutputDir,
    # Приватный ключ подписи обновления. Без него берётся EH_UPDATE_SIGNING_KEY;
    # нет и его: подписи не будет (локальная сборка, в релиз такое не идёт)
    [string]$SigningKeyPath = ''
)

# Финальный шаг: единый дистрибутив.
#
# EditorHelper-Setup-<версия>.exe = EditorHelperSetup.exe (self-contained single file)
# + payload.lzma + хвост-указатель (int64 смещение, int64 длина, magic "EHPAYLD1").
#
# Установщик читает payload прямо из своего exe: при запуске ничего не
# распаковывается во временную папку, окно появляется сразу. Запуск из окна
# zip-архива тоже работает: Проводник извлекает один exe, и в нём есть всё.

$ErrorActionPreference = 'Stop'

# Версия одна на весь продукт и живёт в csproj клиента
$csproj = Join-Path $PSScriptRoot '..\Editor Helper Client\EditorHelper.csproj'
$content = Get-Content $csproj -Raw
if ($content -notmatch '<Version>([^<]+)</Version>') { throw "Version not found in client csproj" }
$version = $Matches[1]

$setupExe = Join-Path $SetupDir 'EditorHelperSetup.exe'
$payload = Join-Path $SetupDir 'payload.lzma'
if (-not (Test-Path $setupExe)) { throw "Setup exe not found: $setupExe" }
if (-not (Test-Path $payload)) { throw "payload.lzma not found: $payload — installer would be broken" }
if ((Get-Item $payload).Length -lt 1MB) { throw "payload.lzma is suspiciously small — check the client's Release\publish.cmd output" }

# Однофайловая публикация кладёт рядом только exe: лишние файлы значат, что
# сборка пошла не однофайловой и установщик без них не запустится
$extra = Get-ChildItem $SetupDir -File | Where-Object { $_.Name -notin @('EditorHelperSetup.exe', 'payload.lzma') }
if ($extra) { throw "Setup publish is not single-file, unexpected files: $($extra.Name -join ', ')" }

$distExe = Join-Path $OutputDir "EditorHelper-Setup-$version.exe"
if (Test-Path $distExe) { Remove-Item $distExe -Force }

$packTool = Join-Path $PSScriptRoot 'EditorHelper.Setup\bin\Release\net8.0\PackTool.exe'
& $packTool attach $setupExe $payload $distExe
if ($LASTEXITCODE -ne 0) { throw "attaching payload failed" }

# --- Проверка готового файла тем же кодом, что работает у пользователя:
# установщик без окна читает вшитый payload до конца и ищет файлы приложения
$check = Start-Process -FilePath $distExe -ArgumentList '--self-check' -Wait -PassThru
if ($check.ExitCode -ne 0) {
    throw "dist self-check failed (exit $($check.ExitCode)), see $env:TEMP\EditorHelper-Setup.log"
}
Write-Output "self-check: ok"

$size = (Get-Item $distExe).Length
Write-Output ("dist: {0} ({1:N1} MB)" -f $distExe, ($size/1MB))

# --- Контрольная сумма для проверки целостности при автообновлении

$hash = (Get-FileHash $distExe -Algorithm SHA256).Hash.ToLowerInvariant()
"$hash  EditorHelper-Setup-$version.exe" | Out-File -FilePath "$distExe.sha256" -Encoding ascii
Write-Output "sha256: $hash"

# --- Подпись обновления (ECDSA). Контрольная сумма ловит порчу файла, подпись ловит подмену

$signer = Join-Path $PSScriptRoot '..\Tools\UpdateSigner\UpdateSigner.csproj'
if ($SigningKeyPath -or $env:EH_UPDATE_SIGNING_KEY) {
    $signArgs = @('run', '--project', $signer, '-c', 'Release', '--', 'sign', '--file', $distExe, '--version', $version, '--out', "$distExe.sig")
    if ($SigningKeyPath) { $signArgs += @('--key', $SigningKeyPath) }
    & dotnet @signArgs
    if ($LASTEXITCODE -ne 0) { throw "signing failed" }
} else {
    Write-Warning "No signing key: $distExe.sig was NOT created. Clients will reject updates from this build."
}
