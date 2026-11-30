# Сквозная проверка глобального отката на изолированном стенде.
#
# Всё локально и временно: сервер Editor Helper на 127.0.0.1 (Development, вход для
# разработки), поддельный GitHub на 127.0.0.1, тестовый клиент текущей сборки в
# %TEMP%\eh-rb-*, реестр — тестовый ключ HKCU\Software\EditorHelperTests\rb-*,
# данные клиента — своя папка (EDITORHELPER_USER_DATA). Настоящая установка Editor
# Helper, боевой сервер и пользователи не затрагиваются. Окна — на втором мониторе
# без активации.
#
# Цель отката — настоящий подписанный установщик beta.11 из rust\dist (ключ релизов
# тот же, что вшит в клиент). Политику подписывает локальный сервер ключом политики
# (-PolicyKey; открытый ключ к нему вшит в клиент).
#
#   powershell -File tools\rollback\rollback-e2e.ps1 [-Scenario rollback|corrupt|interrupted|offline|all] [-Keep]
#
# Нужны: cargo build --release -p eh-app -p eh-setup -p eh-updater -p eh-server
param(
  [ValidateSet('rollback', 'corrupt', 'interrupted', 'offline')][string]$Scenario = 'rollback',
  # Закрытый ключ политики, чей открытый ключ вшит в клиент (в репозитории его нет)
  [string]$PolicyKey = $env:EH_POLICY_KEY_FILE,
  [switch]$Keep
)
$ErrorActionPreference = 'Stop'
# Запуск окон без активации: путь к скрипту — $env:EH_START_NOACTIVATE или по умолчанию
$StartNoActivate = if ($env:EH_START_NOACTIVATE) { $env:EH_START_NOACTIVATE } else { Join-Path $env:USERPROFILE '.claude-tools\start-noactivate.ps1' }
$rust = (Resolve-Path "$PSScriptRoot\..\..").Path
$bin = "$rust\target\release"
foreach ($f in 'EditorHelper.exe', 'EditorHelperSetup.exe', 'EditorHelperUpdater.exe', 'eh-pack.exe', 'editor-helper-server.exe') {
  if (-not (Test-Path "$bin\$f")) { throw "нет сборки: $bin\$f" }
}
$target = '0.6.0-beta.11'
$targetSetup = "$rust\dist\EditorHelper-Setup-$target.exe"
foreach ($f in $targetSetup, "$targetSetup.sha256", "$targetSetup.sig") { if (-not (Test-Path $f)) { throw "нет $f" } }
$policyKey = $PolicyKey
if (-not $policyKey -or -not (Test-Path $policyKey)) { throw 'укажите -PolicyKey <закрытый ключ политики> (или EH_POLICY_KEY_FILE)' }
$toml = Get-Content "$rust\crates\eh-app\Cargo.toml" -Raw
if ($toml -notmatch '(?m)^version = "([^"]+)"') { throw 'нет версии' }
$current = $Matches[1]

$stand = Join-Path $env:TEMP "eh-rb-$(Get-Random)"
$tempBoundary = [IO.Path]::GetFullPath($env:TEMP).TrimEnd('\') + '\'
if (-not [IO.Path]::GetFullPath($stand).StartsWith($tempBoundary,[StringComparison]::OrdinalIgnoreCase)) { throw 'Unsafe test path' }
$serverData = Join-Path $stand 'server-data'
$gh = Join-Path $stand 'gh'
$install = Join-Path $stand 'Editor Helper'
$data = Join-Path $stand 'client-data'
$regKey = "Software\EditorHelperTests\rb-$(Get-Random)"
$serverPort = 5391 + (Get-Random -Maximum 50)
$ghPort = $serverPort + 100
$base = "http://127.0.0.1:$serverPort"
New-Item -ItemType Directory -Force $serverData, "$gh\assets", $data, "$stand\Desktop", "$stand\Programs", "$stand\snaps" | Out-Null
$fails = 0
$procs = @()
function Check($name, $ok) { if ($ok) { "  ok   $name" } else { "  FAIL $name"; $script:fails++ } }

# Окружение всей цепочки (приложение → обновлятор → установщик → приложение)
$env:EDITORHELPER_USER_DATA = $data
$env:EH_ALLOW_SECOND_INSTANCE = '1'
$env:EH_NO_ACTIVATE = '1'
$env:EH_WINDOW_POS = "$(-1920 + 200),$(339 + 120)"
$env:EH_SETUP_REGISTRY_KEY = $regKey
$env:EH_SETUP_DESKTOP_DIR = Join-Path $stand 'Desktop'
$env:EH_SETUP_PROGRAMS_DIR = Join-Path $stand 'Programs'

function Registered() { (Get-ItemProperty "HKCU:\$regKey" -ErrorAction SilentlyContinue).DisplayVersion }
function ManifestVersion() { try { (Get-Content (Join-Path $install 'uninstall\install-manifest.json') -Raw | ConvertFrom-Json).Version } catch { '' } }
function StandApps() { @(Get-Process EditorHelper -ErrorAction SilentlyContinue | Where-Object { $_.Path -and $_.Path.StartsWith($stand) }) }
function FileHash($p) { if (Test-Path $p) { (Get-FileHash $p -Algorithm SHA256).Hash } else { '' } }

try {
  "== стенд $stand (сервер $base, сценарий $Scenario)"
  # Дистрибутив текущей сборки (без подписи: ставится напрямую, не обновлением)
  New-Item -ItemType Directory -Force "$stand\payload" | Out-Null
  Copy-Item "$bin\EditorHelper.exe", "$bin\EditorHelperUpdater.exe" "$stand\payload\"
  & "$bin\eh-pack.exe" pack "$stand\payload" "$stand\payload.ehp" | Out-Null
  $devSetup = "$stand\EditorHelper-Setup-$current.exe"
  & "$bin\eh-pack.exe" attach "$bin\EditorHelperSetup.exe" "$stand\payload.ehp" $devSetup | Out-Null

  # Поддельный GitHub: beta.11 — настоящий подписанный релиз, текущая — в списке без загрузки
  Copy-Item $targetSetup, "$targetSetup.sha256", "$targetSetup.sig" "$gh\assets\"
  $rel = {
    param($tag, $name)
    @{ tag_name = "v$tag"; name = "v$tag"; body = ''; prerelease = $true; draft = $false; published_at = '2026-11-22T20:00:00Z'
       assets = @(@{ name = $name; url = "http://127.0.0.1:$ghPort/asset/$name"; size = 1 },
                  @{ name = "$name.sha256"; url = "http://127.0.0.1:$ghPort/asset/$name.sha256"; size = 1 },
                  @{ name = "$name.sig"; url = "http://127.0.0.1:$ghPort/asset/$name.sig"; size = 1 }) }
  }
  $list = @((& $rel $current "EditorHelper-Setup-$current.exe"), (& $rel $target "EditorHelper-Setup-$target.exe"))
  [IO.File]::WriteAllText("$gh\releases-beta.json", (ConvertTo-Json $list -Depth 6), [Text.UTF8Encoding]::new($false))
  $procs += Start-Process python -ArgumentList '-I', "`"$PSScriptRoot\fake_github.py`"", $ghPort, "`"$gh`"" -WindowStyle Hidden -PassThru -RedirectStandardOutput "$stand\gh.log" -RedirectStandardError "$stand\gh.err"

  # Локальный сервер: режим разработки, ключ политики — тот, что вшит в клиент
  $envServer = @{
    ASPNETCORE_ENVIRONMENT = 'Development'; EDITORHELPER_ENABLE_DEV_LOGIN = 'true'; EDITORHELPER_DATA_DIR = $serverData
    EDITORHELPER_PORT = "$serverPort"; EDITORHELPER_LISTEN = '127.0.0.1'; EDITORHELPER_GITHUB_API_BASE = "http://127.0.0.1:$ghPort"
    EDITORHELPER_STABLE_REPO = 'owner/stable'; EDITORHELPER_BETA_REPO = 'owner/beta'; EDITORHELPER_POLICY_KEY_FILE = $policyKey
    EDITORHELPER_UPDATE_CACHE_SECONDS = '0'; EDITORHELPER_RATE_LIMITING = 'false'; TELEGRAM_USE_POLLING = 'false'
  }
  foreach ($k in $envServer.Keys) { Set-Item "env:$k" $envServer[$k] }
  $procs += Start-Process "$bin\editor-helper-server.exe" -WindowStyle Hidden -PassThru -RedirectStandardOutput "$stand\server.log" -RedirectStandardError "$stand\server.err"
  foreach ($k in $envServer.Keys) { Remove-Item "env:$k" }
  $up = $false
  for ($i = 0; $i -lt 60 -and -not $up; $i++) { Start-Sleep -Milliseconds 250; try { $up = (Invoke-RestMethod "$base/api/v1/health").ok } catch { } }
  if (-not $up) { throw 'сервер не поднялся' }
  $adminToken = (Get-Content "$serverData\admin-token.txt" -Raw).Trim()
  $admin = @{ 'X-Admin-Token' = $adminToken }

  # Тестовый пользователь с бетой (база стенда)
  $start = Invoke-RestMethod "$base/api/v1/auth/dev/start" -Method Post -ContentType 'application/json' -Body '{"displayName":"Тестовый клиент"}'
  $done = Invoke-RestMethod "$base/api/v1/auth/dev/complete" -Method Post -ContentType 'application/json' -Body (@{ requestId = $start.requestId; code = $start.code } | ConvertTo-Json)
  $uid = $done.user.id
  & python -I -c "import sqlite3,sys; c=sqlite3.connect(sys.argv[1]); c.execute('UPDATE users SET is_beta_tester=1 WHERE id=?',(int(sys.argv[2]),)); c.commit()" "$serverData\identity.db" $uid
  Check 'тестовый пользователь — бета-тестер' ((Invoke-RestMethod "$base/api/v1/auth/session" -Headers @{ Authorization = "Bearer $($done.token)" }).isBetaTester)

  # Тестовый клиент текущей версии: установка мастером (сам проходит экраны)
  "== установка $current в $install"
  $env:EH_SETUP_AUTOPILOT = "$stand\snaps"
  $env:EH_SETUP_FOLDER = $install
  $id = & $StartNoActivate -Path $devSetup
  $p = Get-Process -Id $id
  if (-not $p.WaitForExit(180000)) { Stop-Process -Id $id -Force; throw 'установка не завершилась' }
  Remove-Item Env:EH_SETUP_AUTOPILOT, Env:EH_SETUP_FOLDER
  Check "установлена $current (реестр)" ((Registered) -eq $current)
  Check 'обновлятор установлен рядом с приложением' (Test-Path "$install\EditorHelperUpdater.exe")

  # Данные клиента: настройки, сессия (DPAPI, как у приложения), свои файлы
  Add-Type -AssemblyName System.Security
  $settings = @{ CatalogSource = 'remote'; ApiBaseUrl = $base; RequireAuthentication = $true; Language = 'ru'; EffectsEnabled = $false; UpdateBetaChannel = $false }
  [IO.File]::WriteAllText("$data\settings.json", (ConvertTo-Json $settings), [Text.UTF8Encoding]::new($false))
  $sealed = [Security.Cryptography.ProtectedData]::Protect([Text.Encoding]::UTF8.GetBytes($done.token), $null, 'CurrentUser')
  [IO.File]::WriteAllBytes("$data\session.bin", $sealed)
  [IO.File]::WriteAllText("$data\favorites.json", '["card-a","card-b"]')
  [IO.File]::WriteAllText("$data\installed-apps.json", '{"keep":"me"}')
  $before = @{}
  foreach ($f in 'settings.json', 'session.bin', 'favorites.json', 'installed-apps.json') { $before[$f] = FileHash "$data\$f" }

  # Команда отката на сервере: подготовка и тестовый откат для этого аккаунта
  $order = Invoke-RestMethod "$base/admin/api/updates/beta/rollback/prepare" -Method Post -Headers $admin -ContentType 'application/json' -Body (@{ targetTag = "v$target"; reason = 'стенд: проверка отката' } | ConvertTo-Json)
  Check "подготовлен откат $($order.affected -join ',') → $($order.targetVersion)" ($order.targetVersion -eq $target)
  Invoke-RestMethod "$base/admin/api/updates/beta/rollback/test" -Method Post -Headers $admin -ContentType 'application/json' -Body (@{ userIds = @($uid) } | ConvertTo-Json) | Out-Null

  if ($Scenario -eq 'corrupt') { New-Item -ItemType File "$gh\corrupt" | Out-Null }
  if ($Scenario -eq 'interrupted') { New-Item -ItemType File "$gh\fail" | Out-Null }
  if ($Scenario -eq 'offline') { $procs[1] | Stop-Process -Force; Start-Sleep 1 }

  "== запуск клиента $current"
  $appId = & $StartNoActivate -Path "$install\EditorHelper.exe"
  $result = "$data\updater-result.json"
  $deadline = (Get-Date).AddMinutes(4)
  while ((Get-Date) -lt $deadline -and -not (Test-Path $result)) {
    Start-Sleep 2
    if ($Scenario -ne 'rollback' -and (Get-Date) -gt $deadline.AddMinutes(-3)) { break }
  }

  if ($Scenario -eq 'rollback') {
    Check 'обновлятор записал итог' (Test-Path $result)
    $r = if (Test-Path $result) { Get-Content $result -Raw | ConvertFrom-Json } else { $null }
    Check "итог: $($r.status) $($r.error)" ($r.status -eq 'succeeded' -and -not $r.restored)
    Check "в реестре $target" ((Registered) -eq $target)
    Check "манифест установки — $target" ((ManifestVersion) -eq $target)
    Check 'обновлятор не оставил задание' (-not (Test-Path "$data\updater-job.json"))
    foreach ($f in $before.Keys) { Check "данные пользователя не изменились: $f" ((FileHash "$data\$f") -eq $before[$f]) }
    $state = Get-Content "$data\update-state.json" -Raw | ConvertFrom-Json
    Check "команда $($order.id) отмечена выполненной" ($state.doneOrders -contains $order.id)
    $log = Get-Content "$data\logs\updater.log" -Raw -Encoding UTF8 -ErrorAction SilentlyContinue
    Check 'журнал обновлятора: копия установки сделана' ($log -match 'копия')
    # Петли нет: после возврата сервер не предлагает версию выше цели, через минуту всё та же
    "  ждём минуту: откат не должен повторяться, обновление на $current — тоже"
    Start-Sleep 60
    Check "через минуту по-прежнему $target" ((Registered) -eq $target)
    Check 'нового задания обновлятора нет' (-not (Test-Path "$data\updater-job.json"))
    $apps = StandApps
    Check "запущен восстановленный клиент ($($apps.Count))" ($apps.Count -ge 1)
    $check = Invoke-RestMethod "$base/api/v1/updates/check?channel=beta" -Headers @{ Authorization = "Bearer $($done.token)" }
    Check "сервер предлагает не выше $target ($($check.beta.release.tag))" ($check.beta.release.tag -eq "v$target")
  } else {
    Check 'обновлятор не запускался' (-not (Test-Path $result) -and -not (Test-Path "$data\updater-job.json"))
    Check "версия осталась $current" ((Registered) -eq $current)
    Check 'клиент работает' ((StandApps).Count -ge 1)
    foreach ($f in $before.Keys) { Check "данные пользователя не изменились: $f" ((FileHash "$data\$f") -eq $before[$f]) }
    $crash = Get-Content "$data\logs\crash.log" -Raw -ErrorAction SilentlyContinue
    if ($crash) { "  журнал клиента: $(($crash -split "`n" | Select-Object -Last 3) -join ' | ')" }
  }
} finally {
  foreach ($a in StandApps) { Stop-Process -Id $a.Id -Force -ErrorAction SilentlyContinue }
  Get-Process EditorHelperUpdater, EditorHelperSetup -ErrorAction SilentlyContinue | Where-Object { $_.Path -and ($_.Path.StartsWith($stand) -or $_.Path.StartsWith($data)) } | Stop-Process -Force -ErrorAction SilentlyContinue
  foreach ($p in $procs) { if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue } }
  Start-Sleep 1
  Remove-Item "HKCU:\$regKey" -Recurse -ErrorAction SilentlyContinue
  foreach ($k in 'EDITORHELPER_USER_DATA', 'EH_ALLOW_SECOND_INSTANCE', 'EH_NO_ACTIVATE', 'EH_WINDOW_POS', 'EH_SETUP_REGISTRY_KEY', 'EH_SETUP_DESKTOP_DIR', 'EH_SETUP_PROGRAMS_DIR') { Remove-Item "env:$k" -ErrorAction SilentlyContinue }
  $logs = $stand + '-logs'
  New-Item -ItemType Directory -Force $logs | Out-Null
  foreach ($f in "$stand\server.log", "$stand\server.err", "$stand\gh.log", "$data\logs\updater.log", "$data\logs\crash.log", "$data\updater-result.json", "$data\update-state.json") { if (Test-Path $f) { Copy-Item $f $logs } }
  if (-not $Keep) { Remove-Item $stand -Recurse -Force -ErrorAction SilentlyContinue }
  "журналы: $logs"
  if ($fails) { "RESULT: FAIL ($fails)" } else { 'RESULT: PASS' }
}
