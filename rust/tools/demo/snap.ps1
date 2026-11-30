# Визуальная и сценарная проверка Rust-клиента на изолированном стенде: локальный
# Rust-сервер с демо-каталогом и временная папка данных клиента. Боевой сервер и настоящие
# данные пользователя не трогаются. Приложение само делает снимки своего окна
# (take_snapshot) и само нажимает кнопки по сценарию (-Script, сборка с фичей ui-script).
#
#   powershell -File tools\demo\snap.ps1 -Pages home,all,programs,first-detail,settings,auth -Lang ru
#   powershell -File tools\demo\snap.ps1 -Script tools\demo\flows.txt
#   powershell -File tools\demo\snap.ps1 -DemoInstaller -Script tools\demo\install-flow.txt
#   powershell -File tools\demo\snap.ps1 -DemoInstaller -FakeEditors "After Effects=2024" -Script tools\demo\uninstall-flow.txt
param(
  [string[]]$Pages = @('home'),
  [string]$Script,
  [string]$Lang = 'ru',
  [string]$Out = "$env:TEMP\eh-snap",
  [int]$Delay = 2500,
  [int]$Limit = 0,
  [switch]$Release,
  [string]$ClientExe = '',
  [switch]$KeepServer,
  # Карточка с фиктивным установщиком и локальные посты (сценарий install-flow)
  [switch]$DemoInstaller,
  # Рендерер Slint: femtovg (по умолчанию, GPU) или software (процессор — как слабый ПК без видеокарты)
  [string]$Renderer = '',
  # Анимации выключены (как настройка «Эффекты» или системное уменьшение движения)
  [switch]$NoEffects,
  # Внешний сервер вместо локального демо (например, боевой — только чтение, без входа)
  [string]$ApiBaseUrl = '',
  # Подменённые редакторы для проверки нужных программ (сборка ui-script), без настоящих
  # программ: "After Effects=2020,2024;Photoshop=" ("?" — версия не определена)
  [string]$FakeEditors = '',
  # Файл с тем же содержимым: читается при каждой проверке (повторная проверка после «установки»)
  [string]$FakeEditorsFile = '',
  # Карточка программы Adobe After Effects (версии 2020 и 2024) — для кнопки «Найти After Effects»
  [switch]$EditorCard
)
$ErrorActionPreference = 'Stop'
# Запуск окон без активации: путь к скрипту — $env:EH_START_NOACTIVATE или по умолчанию
$StartNoActivate = if ($env:EH_START_NOACTIVATE) { $env:EH_START_NOACTIVATE } else { Join-Path $env:USERPROFILE '.claude-tools\start-noactivate.ps1' }
$rust = Resolve-Path "$PSScriptRoot\..\.."
$profileDir = if ($Release) { 'release' } else { 'debug' }
$server = "$rust\target\$profileDir\editor-helper-server.exe"
$client = "$rust\target\$profileDir\EditorHelper.exe"
if ($ClientExe) { $client = (Resolve-Path -LiteralPath $ClientExe).Path }
foreach ($p in $server, $client) { if (-not (Test-Path $p)) { throw "нет сборки: $p" } }

$port = Get-Random -Minimum 20000 -Maximum 40000
$srvData = Join-Path $env:TEMP "eh-demo-server-$port"
$cliData = Join-Path $env:TEMP "eh-demo-client-$port"
foreach ($taskPath in @($srvData,$cliData)) {
  $resolvedTaskPath = [IO.Path]::GetFullPath($taskPath)
  $tempBoundary = [IO.Path]::GetFullPath($env:TEMP).TrimEnd('\') + '\'
  if (-not $resolvedTaskPath.StartsWith($tempBoundary,[StringComparison]::OrdinalIgnoreCase)) { throw 'Test path must be inside TEMP' }
}
New-Item -ItemType Directory -Force $srvData, $cliData | Out-Null
Copy-Item "$PSScriptRoot\catalog.json" "$srvData\catalog.json"
New-Item -ItemType Directory -Force "$srvData\files" | Out-Null
Copy-Item "$PSScriptRoot\uploads" "$srvData\files\uploads" -Recurse
# Файл для проверки скачивания: 256 КБ текста
$line = [Text.Encoding]::ASCII.GetBytes("// Batch Rename demo script`r`n")
$buf = New-Object byte[] 262144
for ($i = 0; $i -lt $buf.Length; $i++) { $buf[$i] = $line[$i % $line.Length] }
[IO.File]::WriteAllBytes("$srvData\files\uploads\batch-rename.jsx", $buf)

# Безопасный фиктивный установщик (crates/eh-demo-installer) в локальном «посте» 501:
# полный путь установки в интерфейсе без Telegram и без настоящих программ.
# Установщик пишет один файл в папку данных клиента стенда, её удаляют после проверки.
$fake = "$rust\target\release\DemoApp-Setup.exe"
$demoInstall = Join-Path $cliData 'demo-install'
$fakePf = $null
if ($DemoInstaller) {
  if (-not (Test-Path $fake)) { throw "нет $fake — cargo build --release -p eh-demo-installer" }
  $post = "$srvData\posts\501"
  New-Item -ItemType Directory -Force $post | Out-Null
  Copy-Item $fake "$post\DemoApp-Setup.exe"
  [IO.File]::WriteAllText("$post\text.txt", "Demo Installer 1.0 — установщик для проверки", (New-Object Text.UTF8Encoding $false))
  $size = (Get-Item "$post\DemoApp-Setup.exe").Length
  $cat = Get-Content "$srvData\catalog.json" -Raw -Encoding UTF8 | ConvertFrom-Json
  $now = (Get-Date).ToUniversalTime().ToString('o')
  $card = [pscustomobject]@{
    Id = 'demo-installer'; Slug = 'demo-installer'; Title = 'Demo Installer'
    Description = 'Безопасный фиктивный установщик: весь путь от скачивания до проверки на компьютере.'
    Type = 'Program'; Application = 'After Effects'; Category = 'Demo'; Version = '1.0'; Author = 'Editor Helper'
    Tags = @('demo'); InstallationType = 'Installer'; Status = 'published'; IsFree = $true; IsFeatured = $false
    PublishedAt = $now; UpdatedAt = $now; Source = @{ Kind = 'local' }
    Package = [pscustomobject]@{
      Id = 'pkg-demo-1'; Version = '1.0'; PostUrl = 'https://t.me/c/1/501'; Mode = 'auto'; Method = 'installer'
      InstallerPath = 'DemoApp-Setup.exe'
      Detection = @{ Files = @('%EH_DEMO_INSTALL_ROOT%\DemoApp\DemoApp.txt') }
      Files = @(@{ Name = 'DemoApp-Setup.exe'; SizeBytes = $size; MessageId = 501; ChatId = 'c:1'; DocumentId = 5000 })
    }
  }
  # «AutoFix» — тестовая программа с настоящей записью в «Установленных приложениях»
  # пользователя (HKCU, ключ EH-Demo-AutoFix-<версия>) и своим деинсталлятором: две версии
  # разных сборок, чтобы проверить выбор версии, установку, переустановку и удаление.
  $afPkgs = @()
  foreach ($v in @(@{ V = '1.0'; Msg = 502; Build = @{ Kind = 'repack'; Author = 'TestBuilder' } }, @{ V = '2.0'; Msg = 503; Build = @{ Kind = 'official' } })) {
    $dir = "$srvData\posts\$($v.Msg)"
    New-Item -ItemType Directory -Force $dir | Out-Null
    Copy-Item $fake "$dir\AutoFix-Setup.exe"
    [IO.File]::WriteAllText("$dir\text.txt", "AutoFix $($v.V) — тестовая программа", (New-Object Text.UTF8Encoding $false))
    $afPkgs += [pscustomobject]@{
      Id = "pkg-autofix-$($v.V)"; Version = $v.V; PostUrl = "https://t.me/c/1/$($v.Msg)"; Mode = 'auto'; Method = 'installer'
      InstallerPath = 'AutoFix-Setup.exe'; InstallerArgs = "--register --app AutoFix --version $($v.V)"
      Build = $v.Build
      Detection = @{ UninstallName = "AutoFix $($v.V)" }
      Files = @(@{ Name = 'AutoFix-Setup.exe'; SizeBytes = $size; MessageId = $v.Msg; ChatId = 'c:1'; DocumentId = $v.Msg * 10 })
    }
  }
  $autofix = [pscustomobject]@{
    Id = 'autofix'; Slug = 'autofix'; Title = 'AutoFix'
    Description = 'Тестовая программа стенда: ставится в папку стенда и записывает себя в «Установленные приложения» пользователя.'
    Type = 'Program'; Application = 'Windows'; Category = 'Demo'; Version = '2.0'; Author = 'Editor Helper'
    Tags = @('demo'); InstallationType = 'Installer'; Status = 'published'; IsFree = $true; IsFeatured = $false
    PublishedAt = $now; UpdatedAt = $now; Source = @{ Kind = 'local' }
    Package = $afPkgs[1]; ExtraPackages = @($afPkgs[0])
  }
  # Плагин для After Effects: копируется в подменённую папку редактора стенда
  $plugDir = "$srvData\posts\504"
  $plugSrc = Join-Path $srvData 'glow-src\GlowLite'
  New-Item -ItemType Directory -Force $plugDir, $plugSrc | Out-Null
  [IO.File]::WriteAllText("$plugSrc\GlowLite.aex", 'demo plugin', (New-Object Text.UTF8Encoding $false))
  [IO.File]::WriteAllText("$plugSrc\readme.txt", 'Glow Lite demo', (New-Object Text.UTF8Encoding $false))
  Compress-Archive -Path $plugSrc -DestinationPath "$plugDir\GlowLite.zip" -Force
  $plugSize = (Get-Item "$plugDir\GlowLite.zip").Length
  [IO.File]::WriteAllText("$plugDir\text.txt", 'Glow Lite — плагин для проверки', (New-Object Text.UTF8Encoding $false))
  $glow = [pscustomobject]@{
    Id = 'glow-lite'; Slug = 'glow-lite'; Title = 'Glow Lite'
    Description = 'Тестовый плагин стенда: копируется в папку подменённого After Effects.'
    Type = 'Plugin'; Application = 'After Effects'; Category = 'Demo'; Version = '1.0'; Author = 'Editor Helper'
    Tags = @('demo'); InstallationType = 'Installer'; Status = 'published'; IsFree = $true; IsFeatured = $false
    PublishedAt = $now; UpdatedAt = $now; Source = @{ Kind = 'local' }
    Package = [pscustomobject]@{
      Id = 'pkg-glow-1'; Version = '1.0'; PostUrl = 'https://t.me/c/1/504'; Mode = 'auto'; Method = 'copy'
      Target = @{ Kind = 'aePlugins'; Versions = @() }
      Files = @(@{ Name = 'GlowLite.zip'; SizeBytes = $plugSize; MessageId = 504; ChatId = 'c:1'; DocumentId = 5040 })
    }
  }
  $cat.Resources = @($cat.Resources) + $card + $autofix + $glow
  [IO.File]::WriteAllText("$srvData\catalog.json", ($cat | ConvertTo-Json -Depth 12), (New-Object Text.UTF8Encoding $false))
  $env:EDITORHELPER_DEV_POSTS_DIR = "$srvData\posts"
  $env:EH_DEMO_INSTALL_ROOT = $demoInstall
  # Подменённые Program Files стенда: «After Effects 2024» — пустая папка с файлом-признаком
  $fakePf = Join-Path $cliData 'fake-pf'
  New-Item -ItemType Directory -Force "$fakePf\Adobe\Adobe After Effects 2024\Support Files\Plug-ins\Other" | Out-Null
  [IO.File]::WriteAllText("$fakePf\Adobe\Adobe After Effects 2024\Support Files\AfterFX.exe", 'not a program', (New-Object Text.UTF8Encoding $false))
  [IO.File]::WriteAllText("$fakePf\Adobe\Adobe After Effects 2024\Support Files\Plug-ins\Other\Other.aex", 'neighbour', (New-Object Text.UTF8Encoding $false))
  $env:EH_FAKE_PROGRAM_FILES = $fakePf
}
if ($EditorCard) {
  # Только для открытия карточки: файлы версий никуда не скачиваются
  $cat = Get-Content "$srvData\catalog.json" -Raw -Encoding UTF8 | ConvertFrom-Json
  $now = (Get-Date).ToUniversalTime().ToString('o')
  $pkg = { param($id, $v, $msg) [pscustomobject]@{ Id = $id; Version = $v; PostUrl = "https://t.me/c/1/$msg"; Mode = 'auto'; Method = 'installer'
    Files = @(@{ Name = "AE_$v.exe"; SizeBytes = 1048576; MessageId = $msg; ChatId = 'c:1'; DocumentId = $msg * 10 }) } }
  $card = [pscustomobject]@{
    Id = 'adobe-after-effects'; Slug = 'adobe-after-effects'; Title = 'Adobe After Effects'
    Description = 'Программа для визуальных эффектов и моушн-дизайна (демо-карточка проверки).'
    Type = 'Program'; Application = 'After Effects'; Category = 'Demo'; Version = '2024'; Author = 'Adobe'
    Tags = @('demo'); InstallationType = 'Installer'; Status = 'published'; IsFree = $true; IsFeatured = $false
    PublishedAt = $now; UpdatedAt = $now; Source = @{ Kind = 'local' }
    Package = (& $pkg 'ae-2024' '2024' 801)
    ExtraPackages = @((& $pkg 'ae-2020' '2020' 802))
  }
  $cat.Resources = @($cat.Resources) + $card
  [IO.File]::WriteAllText("$srvData\catalog.json", ($cat | ConvertTo-Json -Depth 12), (New-Object Text.UTF8Encoding $false))
}
if ($FakeEditors) { $env:EH_FAKE_EDITORS = $FakeEditors }
if ($FakeEditorsFile) { $env:EH_FAKE_EDITORS = 'file'; $env:EH_FAKE_EDITORS_FILE = $FakeEditorsFile }
$downloads = Join-Path $cliData 'Downloads'
$base = if ($ApiBaseUrl) { $ApiBaseUrl } else { "http://127.0.0.1:$port" }
@{ CatalogSource = 'remote'; ApiBaseUrl = $base; Language = $Lang; EffectsEnabled = (-not $NoEffects); RequireAuthentication = $false; DownloadFolder = $downloads } |
  ConvertTo-Json | Out-File -Encoding utf8 "$cliData\settings.json"

$env:EDITORHELPER_DATA_DIR = $srvData
$env:EDITORHELPER_PORT = "$port"
$env:EDITORHELPER_LISTEN = '127.0.0.1'
$env:ASPNETCORE_ENVIRONMENT = 'Development'
$env:EDITORHELPER_ENABLE_DEV_LOGIN = 'true'
$env:EDITORHELPER_RATE_LIMITING = 'false'
$env:EDITORHELPER_PUBLIC_URL = "http://127.0.0.1:$port"
$srv = $null
if (-not $ApiBaseUrl) { $srv = Start-Process $server -PassThru -WindowStyle Hidden -RedirectStandardOutput "$srvData\out.log" -RedirectStandardError "$srvData\err.log" }
try {
  if ($srv) {
  $ok = $false
  for ($i = 0; $i -lt 50 -and -not $ok; $i++) {
    Start-Sleep -Milliseconds 200
    try { $ok = (Invoke-WebRequest "http://127.0.0.1:$port/api/v1/health" -UseBasicParsing -TimeoutSec 2).StatusCode -eq 200 } catch {}
  }
  if (-not $ok) { Get-Content "$srvData\err.log" -Tail 20; throw 'сервер не поднялся' }
  # Владелец стенда «Хозяин» (Development-вход с этим именем даёт роль Owner)
  $token = (Get-Content "$srvData\admin-token.txt" -Raw).Trim()
  $body = [Text.Encoding]::UTF8.GetBytes('{"displayName":"Хозяин"}')
  Invoke-WebRequest "http://127.0.0.1:$port/api/v1/auth/dev/bootstrap-owner" -Method Post -Body $body -ContentType 'application/json; charset=utf-8' -Headers @{ 'X-Admin-Token' = $token } -UseBasicParsing | Out-Null
  }

  if (Test-Path -LiteralPath $Out) { throw 'Нужна новая папка отчёта' }
  $env:EDITORHELPER_USER_DATA = $cliData
  $env:EH_SNAPSHOT_DIR = $Out
  $env:EH_SNAPSHOT_PAGES = ($Pages -join ',')
  $env:EH_SNAPSHOT_DELAY_MS = "$Delay"
  $env:EH_NO_ACTIVATE = '1'
  if ($Renderer) { $env:EH_RENDERER = $Renderer }
  # Настройки эффектов у приложения нет: -NoEffects = системное «уменьшить движение»
  if ($NoEffects) { $env:EH_REDUCED_MOTION = '1' }
  $env:EH_ALLOW_SECOND_INSTANCE = '1'
  if ($Script) { $env:EH_UI_SCRIPT = (Resolve-Path $Script).Path }
  # Окно создаётся сразу на втором мониторе (слева от основного) и без активации
  $env:EH_WINDOW_POS = "$(-1920 + 60),$(339 + 40)"
  $appPid = & $StartNoActivate -Path $client
  $p = Get-Process -Id $appPid
  # Проверка: окно «Editor Helper» этого процесса действительно на втором мониторе.
  # (MainWindowHandle здесь не годится — это служебное окно winit, а не окно приложения.)
  Add-Type -Name W -Namespace Snap -ErrorAction SilentlyContinue -MemberDefinition @"
public delegate bool EnumProc(System.IntPtr h, System.IntPtr l);
[DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, System.IntPtr l);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(System.IntPtr h, out uint pid);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowTextW(System.IntPtr h, System.Text.StringBuilder s, int n);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(System.IntPtr h);
[DllImport("user32.dll")] public static extern bool GetWindowRect(System.IntPtr h, out RECT r);
public struct RECT { public int Left, Top, Right, Bottom; }
public static System.IntPtr Find(uint pid, string title) {
  System.IntPtr found = System.IntPtr.Zero;
  EnumWindows((h, l) => {
    uint p; GetWindowThreadProcessId(h, out p);
    var s = new System.Text.StringBuilder(256); GetWindowTextW(h, s, 256);
    if (p == pid && IsWindowVisible(h) && s.ToString() == title) { found = h; return false; }
    return true;
  }, System.IntPtr.Zero);
  return found;
}
"@
  $hwnd = [IntPtr]::Zero
  for ($i = 0; $i -lt 75 -and $hwnd -eq [IntPtr]::Zero -and -not $p.HasExited; $i++) { Start-Sleep -Milliseconds 200; $hwnd = [Snap.W]::Find([uint32]$appPid, 'Editor Helper') }
  if ($hwnd -ne [IntPtr]::Zero) {
    $r = New-Object Snap.W+RECT; [Snap.W]::GetWindowRect($hwnd, [ref]$r) | Out-Null
    if ($r.Right -gt 0) { Stop-Process -Id $appPid -Force; throw "окно открылось не на втором мониторе ($($r.Left),$($r.Top)) — закрыто" }
  }
  if ($Limit -le 0) { $Limit = if ($Script) { 300 } else { [int](($Pages.Count * $Delay) / 1000) + 30 } }
  if (-not $p.WaitForExit($Limit * 1000)) { Stop-Process -Id $appPid -Force; Write-Warning 'клиент не завершился сам' }
  if (Test-Path "$Out\script.log") {
    $scriptResult=Get-Content "$Out\script.log" -Raw -Encoding utf8
    Write-Output $scriptResult
    if ($Script -and -not $scriptResult.Contains('RESULT: PASS')) { throw 'UI scenario failed; inspect script.log and fail screenshots' }
  }
  elseif ($Script) { Write-Warning 'нет script.log: клиент собран без фичи ui-script (cargo build -p eh-app --features ui-script)' }
  Get-ChildItem $Out -Filter *.png | ForEach-Object { $_.FullName }
  if (Test-Path $downloads) { '--- загрузки:'; Get-ChildItem $downloads -Recurse -File | ForEach-Object { "$($_.Name) $($_.Length)" } }
  if (Test-Path "$cliData\crash.log") { '--- crash.log'; Get-Content "$cliData\crash.log" -Tail 30 }
  if (Test-Path $demoInstall) { '--- фиктивная установка:'; Get-ChildItem $demoInstall -Recurse -File | ForEach-Object { "$($_.FullName.Substring($demoInstall.Length)) $($_.Length)" } }
  if ($fakePf -and (Test-Path $fakePf)) { '--- подменённые Program Files:'; Get-ChildItem $fakePf -Recurse -File | ForEach-Object { $_.FullName.Substring($fakePf.Length) } }
  if (Test-Path "$cliData\installed-apps.json") { '--- журнал установок:'; Get-Content "$cliData\installed-apps.json" -Encoding utf8 }
  '--- записи стенда в реестре:'; Get-ChildItem 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall' -ErrorAction SilentlyContinue | Where-Object { $_.PSChildName -like 'EH-Demo-*' } | ForEach-Object { $_.PSChildName }
} finally {
  foreach ($k in 'EDITORHELPER_USER_DATA', 'EH_SNAPSHOT_DIR', 'EH_SNAPSHOT_PAGES', 'EH_SNAPSHOT_DELAY_MS', 'EH_NO_ACTIVATE', 'EH_ALLOW_SECOND_INSTANCE', 'EH_UI_SCRIPT', 'EH_WINDOW_POS', 'EDITORHELPER_DATA_DIR', 'EDITORHELPER_PORT', 'EDITORHELPER_LISTEN', 'ASPNETCORE_ENVIRONMENT', 'EDITORHELPER_ENABLE_DEV_LOGIN', 'EDITORHELPER_RATE_LIMITING', 'EDITORHELPER_PUBLIC_URL', 'EDITORHELPER_DEV_POSTS_DIR', 'EH_DEMO_INSTALL_ROOT', 'EH_RENDERER', 'EH_REDUCED_MOTION', 'EH_FAKE_EDITORS', 'EH_FAKE_EDITORS_FILE', 'EH_FAKE_PROGRAM_FILES') { Remove-Item "Env:$k" -ErrorAction SilentlyContinue }
  # Записи тестовых программ стенда в «Установленных приложениях» — только свои ключи EH-Demo-*
  Get-ChildItem 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall' -ErrorAction SilentlyContinue | Where-Object { $_.PSChildName -like 'EH-Demo-*' } | ForEach-Object { '--- убрана запись стенда: ' + $_.PSChildName; Remove-Item $_.PSPath -Recurse -Force }
  if (-not $KeepServer -and $srv) { Stop-Process -Id $srv.Id -Force -ErrorAction SilentlyContinue; $srv.WaitForExit(5000) | Out-Null; Start-Sleep -Milliseconds 200; Remove-Item $srvData, $cliData -Recurse -Force -ErrorAction SilentlyContinue }
  if ($ApiBaseUrl) { Remove-Item $srvData, $cliData -Recurse -Force -ErrorAction SilentlyContinue }
}
