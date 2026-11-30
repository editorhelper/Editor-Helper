# Дистрибутив Rust-версии (аналог Setup\make-setup-dist.ps1):
#   EditorHelper-Setup-<версия>.exe = EditorHelperSetup.exe + payload (EditorHelper.exe)
#   + хвост EHPAYLD1; затем --self-check тем же кодом, что у пользователя, .sha256 и
#   подпись .sig (ключ — -SigningKeyPath или EH_UPDATE_SIGNING_KEY; без ключа подписи не
#   будет, и клиенты такое обновление не примут).
#
#   powershell -File tools\setup\make-dist.ps1 [-OutputDir dist] [-SigningKeyPath key.pem] [-NoBuild]
param(
  [string]$OutputDir = '',
  [string]$SigningKeyPath = '',
  # Сервер по умолчанию для новых установок (как EhDefaultApiBaseUrl у C#-клиента)
  [string]$ApiBaseUrl = 'https://80.47.238.32',
  [switch]$NoBuild,
  # Выпуск без проверок безопасности — только осознанно и с причиной (пишется в журнал)
  [string]$SkipSecurityGate = ''
)
$ErrorActionPreference = 'Stop'
$rust = (Resolve-Path "$PSScriptRoot\..\..").Path
if (-not $OutputDir) { $OutputDir = Join-Path $rust 'dist' }
# Дистрибутив собирается из исходников и кладётся отдельно: не в установленную программу
. "$rust\tools\dev-guard.ps1"
Assert-EhSourceTree $rust
Assert-EhNotInstalledPath $OutputDir 'Папка дистрибутива'
New-Item -ItemType Directory -Force $OutputDir | Out-Null

# Шлюз выпуска: тесты, аудит зависимостей, секреты, ключи. Критическая проблема — нет релиза
if ($SkipSecurityGate) {
  $note = "{0:u} release gate skipped: {1}" -f (Get-Date), $SkipSecurityGate
  Add-Content -Path (Join-Path $OutputDir 'release-gate-skips.log') -Value $note -Encoding utf8
  Write-Warning "Проверки безопасности пропущены: $SkipSecurityGate"
} else {
  & powershell -NoProfile -File "$rust\tools\release-gate.ps1"
  if ($LASTEXITCODE -ne 0) { throw 'Шлюз выпуска не пройден: релиз не собирается. Исправьте проблемы или задайте -SkipSecurityGate "<причина>".' }
}

# Версия одна на продукт: crates/eh-app/Cargo.toml (установщик берёт её же)
$toml = Get-Content "$rust\crates\eh-app\Cargo.toml" -Raw
if ($toml -notmatch '(?m)^version = "([^"]+)"') { throw 'нет version в crates/eh-app/Cargo.toml' }
$version = $Matches[1]

if (-not $NoBuild) {
  Push-Location $rust
  try {
    . "$rust\env.ps1"
    $env:EH_DEFAULT_API_BASE_URL = $ApiBaseUrl
    cargo build --release -p eh-app -p eh-setup -p eh-updater
    if ($LASTEXITCODE -ne 0) { throw 'сборка не удалась' }
  } finally { Pop-Location }
}
$bin = "$rust\target\release"
foreach ($f in 'EditorHelper.exe', 'EditorHelperSetup.exe', 'EditorHelperUpdater.exe', 'eh-pack.exe') { if (-not (Test-Path "$bin\$f")) { throw "нет $bin\$f" } }

$work = [IO.Path]::GetFullPath((Join-Path $env:TEMP ('eh-dist-' + [Guid]::NewGuid().ToString('N'))))
$tempPrefix = [IO.Path]::GetFullPath($env:TEMP).TrimEnd('\') + '\'
if (-not $work.StartsWith($tempPrefix, [StringComparison]::OrdinalIgnoreCase)) { throw 'Unsafe packaging directory' }
New-Item -ItemType Directory -Force "$work\payload" | Out-Null
try {
  Copy-Item "$bin\EditorHelper.exe" "$work\payload\EditorHelper.exe"
  # Обновлятор: ставит версию, проверяет её запуск и возвращает прежнюю при сбое
  Copy-Item "$bin\EditorHelperUpdater.exe" "$work\payload\EditorHelperUpdater.exe"
  & "$bin\eh-pack.exe" pack "$work\payload" "$work\payload.ehp"
  if ($LASTEXITCODE -ne 0) { throw 'упаковка не удалась' }
  $dist = Join-Path $OutputDir "EditorHelper-Setup-$version.exe"
  if (Test-Path $dist) { Remove-Item $dist -Force }
  & "$bin\eh-pack.exe" attach "$bin\EditorHelperSetup.exe" "$work\payload.ehp" $dist
  if ($LASTEXITCODE -ne 0) { throw 'сборка дистрибутива не удалась' }
} finally { Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue }

# Проверка готового файла тем же кодом, что работает у пользователя
# Журнал самопроверки — во временный профиль: сборка не пишет в профиль пользователя
$checkProfile = Join-Path $env:TEMP ('eh-selfcheck-' + [Guid]::NewGuid().ToString('N'))
$previousUserData = $env:EDITORHELPER_USER_DATA
$env:EDITORHELPER_USER_DATA = $checkProfile
try {
  $check = Start-Process -FilePath $dist -ArgumentList '--self-check' -PassThru -WindowStyle Hidden
  $null = $check.Handle
  if (-not $check.WaitForExit(120000)) { Stop-Process -Id $check.Id -Force; throw 'Self-check timeout' }
} finally { $env:EDITORHELPER_USER_DATA = $previousUserData }
if ($check.ExitCode -ne 0) { throw "self-check не прошёл (код $($check.ExitCode)), см. $checkProfile\logs\installer.log" }
Remove-Item -LiteralPath $checkProfile -Recurse -Force -ErrorAction SilentlyContinue
'self-check: ok'
'дистрибутив: {0} ({1:N1} МБ)' -f $dist, ((Get-Item $dist).Length / 1MB)

$hash = (Get-FileHash $dist -Algorithm SHA256).Hash.ToLowerInvariant()
"$hash  EditorHelper-Setup-$version.exe" | Out-File -FilePath "$dist.sha256" -Encoding ascii
"sha256: $hash"

if ($SigningKeyPath) {
  & "$bin\eh-pack.exe" sign $dist $version "$dist.sig" --key $SigningKeyPath
} elseif ($env:EH_UPDATE_SIGNING_KEY) {
  & "$bin\eh-pack.exe" sign $dist $version "$dist.sig"
} else {
  Write-Warning "Нет ключа подписи: $dist.sig НЕ создан. Клиенты не примут обновление из этой сборки."
}
if ($LASTEXITCODE -ne 0) { throw 'подпись не удалась' }

# Универсальный онлайн-установщик EditorHelper_Setup.exe: тот же EditorHelperSetup.exe без
# пакета. Сам находит последнюю стабильную версию на GitHub и проверяет её подпись, поэтому
# к каждому выпуску его пересобирать не нужно. Имя без версии и не начинается с
# «EditorHelper-Setup-»: сервер и клиент не примут его за пакет обновления.
$online = Join-Path $OutputDir 'EditorHelper_Setup.exe'
Copy-Item "$bin\EditorHelperSetup.exe" $online -Force
$onlineHash = (Get-FileHash $online -Algorithm SHA256).Hash.ToLowerInvariant()
"$onlineHash  EditorHelper_Setup.exe" | Out-File -FilePath "$online.sha256" -Encoding ascii
'универсальный установщик: {0} ({1:N1} МБ)' -f $online, ((Get-Item $online).Length / 1MB)
# Прежнее имя (EditorHelper-Online-Setup-<версия>.exe) больше не выпускается
Get-ChildItem -LiteralPath $OutputDir -Filter 'EditorHelper-Online-Setup-*' -ErrorAction SilentlyContinue | Remove-Item -Force

# Кэш сборки сам не чистится и за неделю дорастал до 30 ГБ: заодно убираем устаревшее
if (-not $NoBuild) { & "$rust\tools\trim-target.ps1" -IfOverGB 12 -ApiBaseUrl $ApiBaseUrl }
