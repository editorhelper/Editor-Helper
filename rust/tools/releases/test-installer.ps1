# Проверяет только собственный дистрибутив в новом TEMP-профиле и тестовом HKCU.
param(
  [Parameter(Mandatory=$true)][string]$Installer,
  [Parameter(Mandatory=$true)][string]$ExpectedVersion,
  [string]$ReportDir = ''
)
$ErrorActionPreference = 'Stop'
$Installer = (Resolve-Path -LiteralPath $Installer).Path
if (-not $ReportDir) { $ReportDir = Join-Path $env:TEMP ('eh-release-test-' + [Guid]::NewGuid().ToString('N')) }
if (Test-Path -LiteralPath $ReportDir) { throw 'Для проверки нужна новая пустая папка отчёта.' }
$root = [IO.Path]::GetFullPath($ReportDir)
New-Item -ItemType Directory -Path $root | Out-Null
$target = Join-Path $root 'application'
$regKey = 'Software\EditorHelperTests\release-' + [Guid]::NewGuid().ToString('N')
$names = @('EDITORHELPER_USER_DATA','EH_SETUP_REGISTRY_KEY','EH_SETUP_DESKTOP_DIR','EH_SETUP_PROGRAMS_DIR','EH_SETUP_FOLDER','EH_SETUP_AUTOPILOT','EH_NO_ACTIVATE','EH_RENDERER','EH_ALLOW_SECOND_INSTANCE','EH_SNAPSHOT_DIR','EH_SNAPSHOT_PAGES','EH_SNAPSHOT_DELAY_MS')
$previous = @{}
foreach ($name in $names) { $previous[$name] = [Environment]::GetEnvironmentVariable($name,'Process') }
$checks = @()
function Check($label, $ok) {
  $script:checks += [pscustomobject]@{ name=$label; passed=[bool]$ok }
  if (-not $ok) { throw "Проверка не пройдена: $label" }
  Write-Output "PASS: $label"
}
function Run-Own($file, $arguments) {
  if ($arguments) { $process = Start-Process -FilePath $file -ArgumentList $arguments -PassThru -WindowStyle Hidden }
  else { $process = Start-Process -FilePath $file -PassThru -WindowStyle Hidden }
  $null = $process.Handle
  $until = [DateTime]::UtcNow.AddSeconds(120)
  while (-not $process.WaitForExit(500)) {
    if ([DateTime]::UtcNow -gt $until) { Stop-Process -Id $process.Id -Force; throw 'Истёк срок проверки собственного процесса.' }
  }
  $process.ExitCode
}
try {
  $env:EDITORHELPER_USER_DATA = Join-Path $root 'profile'
  $env:EH_SETUP_REGISTRY_KEY = $regKey
  $env:EH_SETUP_DESKTOP_DIR = Join-Path $root 'desktop'
  $env:EH_SETUP_PROGRAMS_DIR = Join-Path $root 'programs'
  $env:EH_SETUP_FOLDER = $target
  $env:EH_SETUP_AUTOPILOT = Join-Path $root 'setup-snapshots'
  $env:EH_NO_ACTIVATE = '1'
  $env:EH_RENDERER = 'software'
  New-Item -ItemType Directory -Force -Path $env:EDITORHELPER_USER_DATA | Out-Null
  [IO.File]::WriteAllText((Join-Path $env:EDITORHELPER_USER_DATA 'preserve-me.txt'), 'user-data-sentinel')
  Check 'Целостность payload' ((Run-Own $Installer '--self-check') -eq 0)
  Check 'Установка в TEMP' ((Run-Own $Installer ('--update --no-launch --install-dir "{0}"' -f $target)) -eq 0)
  Check 'Клиент установлен' (Test-Path -LiteralPath (Join-Path $target 'EditorHelper.exe'))
  Check 'Независимый updater установлен' (Test-Path -LiteralPath (Join-Path $target 'EditorHelperUpdater.exe'))
  $manifest = Get-Content -LiteralPath (Join-Path $target 'uninstall\install-manifest.json') -Raw -Encoding UTF8 | ConvertFrom-Json
  Check 'Версия соответствует релизу' ($manifest.Version -eq $ExpectedVersion)
  Check 'Тестовая регистрация Windows' (Test-Path -LiteralPath ("HKCU:\" + $regKey))
  [IO.File]::WriteAllText((Join-Path $target 'user-note.txt'), 'preserve-user-file')
  Check 'Повторное обновление' ((Run-Own $Installer ('--update --no-launch --install-dir "{0}"' -f $target)) -eq 0)
  Check 'Пользовательский файл сохранён при обновлении' ((Get-Content -LiteralPath (Join-Path $target 'user-note.txt') -Raw) -eq 'preserve-user-file')
  # Запуск установленного EXE: local-каталог без сети, ссылок и установок.
  $catalogDir = Join-Path $target 'Data\Catalog'
  New-Item -ItemType Directory -Force -Path $catalogDir | Out-Null
  [IO.File]::WriteAllText((Join-Path $catalogDir 'catalog.json'), '{"resources":[]}')
  [IO.File]::WriteAllText((Join-Path $env:EDITORHELPER_USER_DATA 'settings.json'), '{"CatalogSource":"local","ApiBaseUrl":"http://127.0.0.1:1","EffectsEnabled":false}')
  $env:EH_ALLOW_SECOND_INSTANCE = '1'
  $env:EH_SNAPSHOT_DIR = Join-Path $root 'client-snapshots'
  $env:EH_SNAPSHOT_PAGES = 'home,settings'
  $env:EH_SNAPSHOT_DELAY_MS = '750'
  Check 'Запуск установленного клиента' ((Run-Own (Join-Path $target 'EditorHelper.exe') '') -eq 0)
  Check 'Окно клиента отрисовано' (@(Get-ChildItem -LiteralPath $env:EH_SNAPSHOT_DIR -Filter '*.png').Count -eq 2)
  Check 'Удаление собственной тестовой установки' ((Run-Own (Join-Path $target 'uninstall\EditorHelperSetup.exe') '--uninstall --no-launch') -eq 0)
  Check 'Бинарники удалены' (-not (Test-Path -LiteralPath (Join-Path $target 'EditorHelper.exe')))
  Check 'Пользовательский файл сохранён при удалении' ((Get-Content -LiteralPath (Join-Path $target 'user-note.txt') -Raw) -eq 'preserve-user-file')
  Check 'Пользовательский профиль сохранён' ((Get-Content -LiteralPath (Join-Path $env:EDITORHELPER_USER_DATA 'preserve-me.txt') -Raw) -eq 'user-data-sentinel')
  Check 'Тестовая регистрация снята' (-not (Test-Path -LiteralPath ("HKCU:\" + $regKey)))
} finally {
  $checks | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $root 'checks.json') -Encoding UTF8
  foreach ($name in $names) { [Environment]::SetEnvironmentVariable($name,$previous[$name],'Process') }
  # Только созданный этой проверкой случайный тестовый ключ, никогда реальная запись.
  if (Test-Path -LiteralPath ("HKCU:\" + $regKey)) { Remove-Item -LiteralPath ("HKCU:\" + $regKey) -Recurse -Force }
}
Write-Output "Отчёт и логи: $root"
