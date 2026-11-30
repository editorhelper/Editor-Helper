# Только сборка с ui-script, отдельный профиль, перехват ссылок вместо Telegram.
param([string]$Client = '', [string]$ReportDir = '')
$ErrorActionPreference = 'Stop'
$rust = (Resolve-Path "$PSScriptRoot\..\..").Path
if (-not $Client) { $Client = Join-Path $rust 'target\debug\EditorHelper.exe' }
$Client = (Resolve-Path -LiteralPath $Client).Path
$binary = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($Client))
if (-not $binary.Contains('EH_CAPTURE_LINKS_FILE') -or -not $binary.Contains('logburst')) { throw 'Нужна сборка eh-app --features ui-script' }
if (-not $ReportDir) { $ReportDir = Join-Path $env:TEMP ('eh-logs-ui-' + [Guid]::NewGuid().ToString('N')) }
if (Test-Path -LiteralPath $ReportDir) { throw 'Нужна новая папка отчёта' }
$root = [IO.Path]::GetFullPath($ReportDir)
$names = @('EDITORHELPER_USER_DATA','EH_UI_SCRIPT','EH_SNAPSHOT_DIR','EH_SNAPSHOT_PAGES','EH_LOG_EXPORT_FILE','EH_CAPTURE_LINKS_FILE','EH_WINDOW_POS','EH_NO_ACTIVATE','EH_ALLOW_SECOND_INSTANCE')
$previous = @{}
foreach ($name in $names) { $previous[$name] = [Environment]::GetEnvironmentVariable($name,'Process') }
function Run-Client {
  $process = Start-Process -FilePath (Join-Path $root 'app\EditorHelper.exe') -PassThru -WindowStyle Hidden -RedirectStandardOutput (Join-Path $env:EH_SNAPSHOT_DIR 'stdout.txt') -RedirectStandardError (Join-Path $env:EH_SNAPSHOT_DIR 'stderr.txt')
  $null = $process.Handle
  $until = [DateTime]::UtcNow.AddSeconds(100)
  while (-not $process.WaitForExit(500)) { if ([DateTime]::UtcNow -gt $until) { Stop-Process -Id $process.Id -Force; throw 'UI timeout' } }
  if ($process.ExitCode -ne 0) { throw "UI exit $($process.ExitCode)" }
}
try {
  New-Item -ItemType Directory -Force -Path "$root\app\Data\Catalog", "$root\profile", "$root\first", "$root\restart" | Out-Null
  Copy-Item -LiteralPath $Client -Destination "$root\app\EditorHelper.exe"
  [IO.File]::WriteAllText("$root\app\Data\Catalog\catalog.json", '{"resources":[]}')
  [IO.File]::WriteAllText("$root\profile\settings.json", '{"CatalogSource":"local","ApiBaseUrl":"http://127.0.0.1:1","Language":"ru","EffectsEnabled":true}')
  $env:EDITORHELPER_USER_DATA = "$root\profile"
  $env:EH_UI_SCRIPT = Join-Path $rust 'tools\demo\logs-flow.txt'
  $env:EH_SNAPSHOT_DIR = "$root\first"
  $env:EH_CAPTURE_LINKS_FILE = "$root\links.txt"
  $env:EH_LOG_EXPORT_FILE = "$root\export.log"
  $env:EH_WINDOW_POS = '-1720,459'
  $env:EH_NO_ACTIVATE = '1'
  $env:EH_ALLOW_SECOND_INSTANCE = '1'
  Run-Client
  $scriptLog = Get-Content -LiteralPath "$root\first\script.log" -Raw -Encoding UTF8
  if (-not $scriptLog.Contains('RESULT: PASS')) { throw 'UI script failed; see script.log' }
  $links = @(Get-Content -LiteralPath "$root\links.txt" -Encoding UTF8)
  if ($links -notcontains 'https://t.me/editorhelper_support' -or $links -notcontains 'https://t.me/editorhelpers') { throw 'Official link mismatch' }
  $export = Get-Content -LiteralPath "$root\export.log" -Raw -Encoding UTF8
  if (-not $export.Contains('burst complete') -or $export.Contains('Bearer test-secret')) { throw 'Export missing or unsafe' }
  $before = Get-Content -LiteralPath "$root\profile\logs\editor-helper.log" -Raw -Encoding UTF8
  if (-not $before.Contains('burst complete')) { throw 'Clear view removed disk history' }
  $restartScript = "$root\restart.txt"
  [IO.File]::WriteAllText($restartScript, "stoponfail`nwait 1000`nact Логи`nwaitfor ~burst complete`nsnap logs-history`nnojobs`n", (New-Object Text.UTF8Encoding $false))
  $env:EH_UI_SCRIPT = $restartScript
  $env:EH_SNAPSHOT_DIR = "$root\restart"
  Run-Client
  if (-not (Get-Content "$root\restart\script.log" -Raw -Encoding UTF8).Contains('RESULT: PASS')) { throw 'Persistent history failed' }
  Write-Output "PASS: UI, official links, 20000 events, export, clear, persistent history. Report: $root"
} finally {
  foreach ($name in $names) { [Environment]::SetEnvironmentVariable($name,$previous[$name],'Process') }
}
