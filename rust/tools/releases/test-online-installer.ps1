# Онлайн-установщик на поддельном GitHub (только localhost): ставит последнюю стабильную
# версию, отказывается от подменённого файла и сообщает об отсутствии релиза.
# Тестовый HKCU-ключ, папки и профиль — новые, во временной папке; удаляются в конце.
#
#   powershell -File tools\releases\test-online-installer.ps1 -OnlineInstaller <EditorHelper-Online-Setup-X.exe> -PreparedDir <папка с полным установщиком> -ExpectedVersion X
param(
  [Parameter(Mandatory=$true)][string]$OnlineInstaller,
  [Parameter(Mandatory=$true)][string]$PreparedDir,
  [Parameter(Mandatory=$true)][string]$ExpectedVersion,
  [string]$ReportDir = ''
)
$ErrorActionPreference = 'Stop'
$OnlineInstaller = (Resolve-Path -LiteralPath $OnlineInstaller).Path
$PreparedDir = (Resolve-Path -LiteralPath $PreparedDir).Path
if (-not $ReportDir) { $ReportDir = Join-Path $env:TEMP ('eh-online-test-' + [Guid]::NewGuid().ToString('N')) }
if (Test-Path -LiteralPath $ReportDir) { throw 'Нужна новая пустая папка отчёта.' }
$root = [IO.Path]::GetFullPath($ReportDir)
New-Item -ItemType Directory -Path $root | Out-Null
$name = "EditorHelper-Setup-$ExpectedVersion.exe"
foreach ($f in @($name, "$name.sha256", "$name.sig")) { if (-not (Test-Path -LiteralPath (Join-Path $PreparedDir $f))) { throw "Нет $f" } }

# Поддельный GitHub: релизы и файлы
$gh = Join-Path $root 'github'
New-Item -ItemType Directory -Force -Path (Join-Path $gh 'assets') | Out-Null
foreach ($f in @($name, "$name.sha256", "$name.sig")) { Copy-Item -LiteralPath (Join-Path $PreparedDir $f) (Join-Path $gh 'assets') }
$port = Get-Random -Minimum 20000 -Maximum 40000
$asset = { param($n) @{ name = $n; size = (Get-Item -LiteralPath (Join-Path $gh "assets\$n")).Length; browser_download_url = "http://127.0.0.1:$port/asset/$n" } }
$releases = @(
  # Новее, но предварительная — не должна выбираться
  @{ tag_name = "v$ExpectedVersion-beta.99"; draft = $false; prerelease = $true; assets = @() },
  @{ tag_name = "v$ExpectedVersion"; draft = $false; prerelease = $false; assets = @((& $asset $name), (& $asset "$name.sha256"), (& $asset "$name.sig")) }
)
$releasesJson = ConvertTo-Json -InputObject $releases -Depth 6
[IO.File]::WriteAllText((Join-Path $gh 'releases-Editor-Helper.json'), $releasesJson)
$server = Start-Process -FilePath python -ArgumentList @('-I', "`"$PSScriptRoot\..\rollback\fake_github.py`"", $port, "`"$gh`"") -PassThru -WindowStyle Hidden
Start-Sleep -Milliseconds 800

$names = @('EDITORHELPER_USER_DATA','EH_SETUP_REGISTRY_KEY','EH_SETUP_DESKTOP_DIR','EH_SETUP_PROGRAMS_DIR','EH_SETUP_FOLDER','EH_SETUP_AUTOPILOT','EH_NO_ACTIVATE','EH_RENDERER','EH_SETUP_RELEASES_API')
$previous = @{}
foreach ($n in $names) { $previous[$n] = [Environment]::GetEnvironmentVariable($n, 'Process') }
$keys = @()
$checks = @()
function Check($label, $ok) {
  $script:checks += [pscustomobject]@{ name = $label; passed = [bool]$ok }
  if (-not $ok) { throw "Проверка не пройдена: $label" }
  Write-Output "PASS: $label"
}
function Run-Online($case) {
  $dir = Join-Path $root $case
  $script:keys += 'Software\EditorHelperTests\online-' + [Guid]::NewGuid().ToString('N')
  $env:EH_SETUP_REGISTRY_KEY = $script:keys[-1]
  $env:EDITORHELPER_USER_DATA = Join-Path $dir 'profile'
  $env:EH_SETUP_DESKTOP_DIR = Join-Path $dir 'desktop'
  $env:EH_SETUP_PROGRAMS_DIR = Join-Path $dir 'programs'
  $env:EH_SETUP_FOLDER = Join-Path $dir 'application'
  $env:EH_SETUP_AUTOPILOT = Join-Path $dir 'snapshots'
  $env:EH_SETUP_RELEASES_API = "http://127.0.0.1:$port"
  $env:EH_NO_ACTIVATE = '1'
  $env:EH_RENDERER = 'software'
  $p = Start-Process -FilePath $OnlineInstaller -PassThru -WindowStyle Hidden
  $null = $p.Handle
  if (-not $p.WaitForExit(180000)) { Stop-Process -Id $p.Id -Force; throw "Истёк срок: $case" }
  @{ code = $p.ExitCode; dir = $dir; app = $env:EH_SETUP_FOLDER; key = $script:keys[-1] }
}
try {
  # 1. Последняя стабильная версия ставится
  $ok = Run-Online 'install'
  Check 'Онлайн-установка завершилась успешно' ($ok.code -eq 0)
  Check 'Приложение установлено' (Test-Path -LiteralPath (Join-Path $ok.app 'EditorHelper.exe'))
  Check 'Обновлятор установлен' (Test-Path -LiteralPath (Join-Path $ok.app 'EditorHelperUpdater.exe'))
  $manifest = Get-Content -LiteralPath (Join-Path $ok.app 'uninstall\install-manifest.json') -Raw -Encoding UTF8 | ConvertFrom-Json
  Check "Установлена версия из релиза ($ExpectedVersion), а не предварительная" ($manifest.Version -eq $ExpectedVersion)
  Check 'Деинсталлятор на месте' (Test-Path -LiteralPath (Join-Path $ok.app 'uninstall\EditorHelperSetup.exe'))
  $reg = Get-ItemProperty -LiteralPath ("HKCU:\" + $ok.key)
  Check 'Регистрация с версией релиза' ($reg.DisplayVersion -eq $ExpectedVersion)
  Check 'Временные файлы загрузки убраны' (@(Get-ChildItem -LiteralPath $env:TEMP -Filter 'EditorHelper-Online-*' -ErrorAction SilentlyContinue | Where-Object { $_.LastWriteTime -gt (Get-Date).AddMinutes(-5) }).Count -eq 0)
  $env:EH_SETUP_AUTOPILOT = Join-Path $ok.dir 'uninstall-snapshots'
  $u = Start-Process -FilePath (Join-Path $ok.app 'uninstall\EditorHelperSetup.exe') -ArgumentList '--uninstall' -PassThru -WindowStyle Hidden
  $null = $u.Handle
  if (-not $u.WaitForExit(120000)) { Stop-Process -Id $u.Id -Force; throw 'Истёк срок удаления' }
  Check 'Удаление онлайн-установки' ($u.ExitCode -eq 0 -and -not (Test-Path -LiteralPath (Join-Path $ok.app 'EditorHelper.exe')))

  # 2. Подменённый файл не устанавливается
  New-Item -ItemType File -Path (Join-Path $gh 'corrupt') | Out-Null
  $bad = Run-Online 'corrupt'
  Remove-Item -LiteralPath (Join-Path $gh 'corrupt')
  Check 'Подменённый файл отклонён' ($bad.code -ne 0)
  Check 'При подмене ничего не установлено' (-not (Test-Path -LiteralPath (Join-Path $bad.app 'EditorHelper.exe')))
  Check 'Ошибка показана человеку' (Test-Path -LiteralPath (Join-Path $bad.dir 'snapshots\03-error.png'))

  # 3. Стабильных релизов нет
  [IO.File]::WriteAllText((Join-Path $gh 'releases-Editor-Helper.json'), '[{"tag_name":"v9.9.9-beta.1","draft":false,"prerelease":true,"assets":[]}]')
  $none = Run-Online 'no-release'
  Check 'Без стабильного релиза установка не идёт' ($none.code -ne 0 -and -not (Test-Path -LiteralPath (Join-Path $none.app 'EditorHelper.exe')))
} finally {
  $checks | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $root 'checks.json') -Encoding UTF8
  foreach ($n in $names) { [Environment]::SetEnvironmentVariable($n, $previous[$n], 'Process') }
  # Только созданные этой проверкой случайные тестовые ключи
  foreach ($k in $keys) { if (Test-Path -LiteralPath ("HKCU:\" + $k)) { Remove-Item -LiteralPath ("HKCU:\" + $k) -Recurse -Force } }
  if ($server -and -not $server.HasExited) { Stop-Process -Id $server.Id -Force }
}
Write-Output "Отчёт, снимки и журналы: $root"
