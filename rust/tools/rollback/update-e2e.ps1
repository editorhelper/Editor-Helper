# Обычное обновление через обновлятор на настоящих подписанных файлах, изолированно:
# установка <From> (подписанный дистрибутив из rust\dist) во временную папку с тестовым
# ключом реестра, затем EditorHelperUpdater ставит <To> (тоже подписанный дистрибутив),
# запускает его и ждёт признака здоровья. Сервер не нужен.
#
#   powershell -File tools\rollback\update-e2e.ps1 -From 0.6.0-beta.11 -To 0.6.0-beta.12
param(
  [string]$From = '0.6.0-beta.11',
  [string]$To = '0.6.0-beta.12',
  [switch]$Keep
)
$ErrorActionPreference = 'Stop'
$StartNoActivate = if ($env:EH_START_NOACTIVATE) { $env:EH_START_NOACTIVATE } else { Join-Path $env:USERPROFILE '.claude-tools\start-noactivate.ps1' }
$rust = (Resolve-Path "$PSScriptRoot\..\..").Path
$fromSetup = "$rust\dist\EditorHelper-Setup-$From.exe"
$toSetup = "$rust\dist\EditorHelper-Setup-$To.exe"
$updater = "$rust\target\release\EditorHelperUpdater.exe"
foreach ($f in $fromSetup, $toSetup, "$toSetup.sig", "$toSetup.sha256", $updater) { if (-not (Test-Path $f)) { throw "нет $f" } }

$stand = Join-Path $env:TEMP "eh-up-$(Get-Random)"
$install = Join-Path $stand 'Editor Helper'
$data = Join-Path $stand 'client-data'
$regKey = "Software\EditorHelperTests\up-$(Get-Random)"
New-Item -ItemType Directory -Force $data, "$stand\Desktop", "$stand\Programs", "$stand\snaps" | Out-Null
$fails = 0
function Check($name, $ok) { if ($ok) { "  ok   $name" } else { "  FAIL $name"; $script:fails++ } }
function Registered() { (Get-ItemProperty "HKCU:\$regKey" -ErrorAction SilentlyContinue).DisplayVersion }
function ManifestVersion() { try { (Get-Content (Join-Path $install 'uninstall\install-manifest.json') -Raw | ConvertFrom-Json).Version } catch { '' } }
function FileHash($p) { if (Test-Path $p) { (Get-FileHash $p -Algorithm SHA256).Hash } else { '' } }

$env:EDITORHELPER_USER_DATA = $data
$env:EH_ALLOW_SECOND_INSTANCE = '1'
$env:EH_NO_ACTIVATE = '1'
$env:EH_WINDOW_POS = "$(-1920 + 200),$(339 + 120)"
$env:EH_SETUP_REGISTRY_KEY = $regKey
$env:EH_SETUP_DESKTOP_DIR = Join-Path $stand 'Desktop'
$env:EH_SETUP_PROGRAMS_DIR = Join-Path $stand 'Programs'
try {
  "== установка $From в $install"
  $env:EH_SETUP_AUTOPILOT = "$stand\snaps"
  $env:EH_SETUP_FOLDER = $install
  $p = Get-Process -Id (& $StartNoActivate -Path $fromSetup)
  if (-not $p.WaitForExit(180000)) { Stop-Process -Id $p.Id -Force; throw 'установка не завершилась' }
  Remove-Item Env:EH_SETUP_AUTOPILOT, Env:EH_SETUP_FOLDER
  Check "установлена $From" ((Registered) -eq $From -and (ManifestVersion) -eq $From)

  # Данные пользователя, которые обновление не должно тронуть (сервер не нужен: без входа)
  [IO.File]::WriteAllText("$data\settings.json", '{"CatalogSource":"remote","ApiBaseUrl":"https://127.0.0.1:9","Language":"ru","EffectsEnabled":false}')
  [IO.File]::WriteAllText("$data\favorites.json", '["card-a"]')
  $before = @{ 'settings.json' = (FileHash "$data\settings.json"); 'favorites.json' = (FileHash "$data\favorites.json") }

  "== обновление $From → $To обновлятором"
  $installer = Join-Path $stand (Split-Path $toSetup -Leaf)
  Copy-Item $toSetup $installer
  $job = @{
    id = "update-$To"; kind = 'update'; channel = 'beta'; fromVersion = $From; toVersion = $To
    installer = $installer; installerSha256 = (Get-FileHash $installer -Algorithm SHA256).Hash.ToLower()
    signature = (Get-Content "$toSetup.sig" -Raw).Trim(); installDir = $install; waitPid = $null
    healthTimeoutSeconds = 120; createdAt = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
  }
  New-Item -ItemType Directory -Force "$data\updater" | Out-Null
  [IO.File]::WriteAllText("$data\updater-job.json", (ConvertTo-Json $job), [Text.UTF8Encoding]::new($false))
  Copy-Item $updater "$data\updater\EditorHelperUpdater.exe"
  $u = Start-Process "$data\updater\EditorHelperUpdater.exe" -ArgumentList '--job', "`"$data\updater-job.json`"" -PassThru
  if (-not $u.WaitForExit(300000)) { Stop-Process -Id $u.Id -Force; throw 'обновлятор не завершился' }
  $r = Get-Content "$data\updater-result.json" -Raw -Encoding UTF8 | ConvertFrom-Json
  Check "итог обновлятора: $($r.status) $($r.error)" ($u.ExitCode -eq 0 -and $r.status -eq 'succeeded' -and -not $r.restored)
  Check "установлена $To (реестр и манифест)" ((Registered) -eq $To -and (ManifestVersion) -eq $To)
  $h = Get-Content "$data\health.json" -Raw -Encoding UTF8 | ConvertFrom-Json
  Check "новая версия подтвердила запуск (health.json $($h.version))" ($h.version -eq $To -and $h.healthyAt)
  Check 'обновлятор установлен рядом с приложением' (Test-Path "$install\EditorHelperUpdater.exe")
  foreach ($f in $before.Keys) { Check "данные пользователя не изменились: $f" ((FileHash "$data\$f") -eq $before[$f]) }
  $apps = @(Get-Process EditorHelper -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq "$install\EditorHelper.exe" })
  Check 'работает обновлённое приложение из папки установки' ($apps.Count -ge 1)
} finally {
  Get-Process EditorHelper, EditorHelperSetup, EditorHelperUpdater -ErrorAction SilentlyContinue | Where-Object { $_.Path -and ($_.Path.StartsWith($stand)) } | Stop-Process -Force -ErrorAction SilentlyContinue
  Start-Sleep 1
  Remove-Item "HKCU:\$regKey" -Recurse -ErrorAction SilentlyContinue
  foreach ($k in 'EDITORHELPER_USER_DATA', 'EH_ALLOW_SECOND_INSTANCE', 'EH_NO_ACTIVATE', 'EH_WINDOW_POS', 'EH_SETUP_REGISTRY_KEY', 'EH_SETUP_DESKTOP_DIR', 'EH_SETUP_PROGRAMS_DIR') { Remove-Item "env:$k" -ErrorAction SilentlyContinue }
  if (-not $Keep) { Remove-Item $stand -Recurse -Force -ErrorAction SilentlyContinue }
  if ($fails) { "RESULT: FAIL ($fails)" } else { 'RESULT: PASS' }
}
