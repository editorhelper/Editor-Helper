# По умолчанию только план. Запись в GitHub/API возможна лишь с -Publish и точной версией.
param(
  [Parameter(Mandatory=$true)][string]$PreparedDir,
  [string]$Repository = 'editorhelper/Editor-Helper',
  [string]$RecoveryRepository = '',
  [string]$ApiBaseUrl = 'https://80.47.238.32',
  [string]$NotesFile = '',
  [switch]$Publish,
  [string]$ConfirmVersion = ''
)
$ErrorActionPreference = 'Stop'
$rust = (Resolve-Path "$PSScriptRoot\..\..").Path
$PreparedDir = (Resolve-Path -LiteralPath $PreparedDir).Path
$manifest = Get-Content -LiteralPath (Join-Path $PreparedDir 'release-manifest.json') -Raw -Encoding UTF8 | ConvertFrom-Json
$version = [string]$manifest.version
if ($manifest.channel -ne 'stable' -or $version -notmatch '^\d+\.\d+\.\d+$') { throw 'Требуется подготовленный Stable, без prerelease.' }
if ($Repository -notmatch '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$') { throw 'Неверный репозиторий.' }
$name = "EditorHelper-Setup-$version.exe"
$installer = Join-Path $PreparedDir $name
$expected = @($name, "$name.sha256", "$name.sig")
foreach ($file in $expected) {
  $row = @($manifest.files | Where-Object { $_.name -eq $file })
  if ($row.Count -ne 1) { throw "Нет однозначного артефакта: $file" }
  $path = Join-Path $PreparedDir $file
  if (-not (Test-Path -LiteralPath $path) -or (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant() -ne $row[0].sha256) { throw "Артефакт изменён: $file" }
}
if ($manifest.installerTest -ne 'passed' -or $manifest.signature -ne 'EHUPD1 verified') { throw 'Подготовка/проверка установщика не завершена.' }
if (-not $Publish) {
  Write-Output "ПЛАН: $Repository / v$version / $name"
  Write-Output 'Далее: проверка подписи и Owner API, независимый recovery archive, draft, проверка загрузки, публикация, Stable API и проверка backend кнопки бота.'
  Write-Output 'НИЧЕГО НЕ ОПУБЛИКОВАНО. Нужны отдельное разрешение, -Publish и -ConfirmVersion с точной версией.'
  return
}
if ($ConfirmVersion -cne $version) { throw 'Публикация не подтверждена: ConfirmVersion должен точно совпадать с версией.' }
if ($manifest.sourceDirty -ne $false) { throw 'Публиковать можно только артефакт из чистого зафиксированного исходного состояния.' }
if (-not $RecoveryRepository -or $RecoveryRepository -eq $Repository -or $RecoveryRepository -notmatch '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$') { throw 'Нужен отдельный заранее настроенный recovery repository.' }
if (-not $env:EH_RELEASE_OWNER_SESSION) { throw 'Нужна свежая Owner-сессия через EH_RELEASE_OWNER_SESSION; статичный admin token не используется.' }
if (-not $NotesFile -or -not (Test-Path -LiteralPath $NotesFile)) { throw 'Нужен проверенный файл release notes.' }
if ($ApiBaseUrl -notmatch '^https://') { throw 'Production API должен использовать HTTPS.' }
if ($manifest.sourceCommit -notmatch '^[0-9a-f]{40}$') { throw 'Не зафиксирован source commit.' }
function Gh([string[]]$GhArgs) {
  & gh @GhArgs
  if ($LASTEXITCODE -ne 0) { throw 'Операция GitHub не выполнена. Релизы автоматически не удаляются.' }
}
. "$rust\env.ps1"
$verifier = Join-Path $rust 'target\release\examples\verify_update.exe'
if (-not (Test-Path -LiteralPath $verifier)) { throw 'Сначала соберите release verifier.' }
& $verifier $installer $version
if ($LASTEXITCODE -ne 0) { throw 'Подпись не подтверждена.' }
$headers = @{Authorization=('Bearer ' + $env:EH_RELEASE_OWNER_SESSION)}
$base = $ApiBaseUrl.TrimEnd('/')
try { $null = Invoke-RestMethod -Uri "$base/admin/api/updates" -Headers $headers -TimeoutSec 30 } catch { throw 'Owner API недоступен или сессия истекла. Публикация не начата.' }
try {
  $null = Invoke-WebRequest -UseBasicParsing -Uri "$base/admin/api/updates/stable/installer-check" -Method Head -Headers $headers -TimeoutSec 30
} catch {
  $status = 0
  if ($_.Exception.Response) { $status = [int]$_.Exception.Response.StatusCode }
  if ($status -ne 405) { throw 'Сначала разверните сервер с проверкой Stable installer; публикация не начата.' }
}
Gh -GhArgs @('repo','view',$RecoveryRepository,'--json','nameWithOwner')
Gh -GhArgs @('api',"repos/$Repository/commits/$($manifest.sourceCommit)",'--jq','.sha')
$tag = 'v' + $version
# Не перезаписывать существующий релиз, в том числе draft.
$oldPreference = $ErrorActionPreference
$ErrorActionPreference = 'Continue'
& gh release view $tag --repo $Repository --json tagName 2>$null | Out-Null
$exists = $LASTEXITCODE -eq 0
$ErrorActionPreference = $oldPreference
if ($exists) { throw 'Релиз с таким тегом уже существует; автоматическая замена запрещена.' }

$work = Join-Path $env:TEMP ('eh-publish-' + [Guid]::NewGuid().ToString('N'))
$backup = Join-Path $work 'previous-releases'
New-Item -ItemType Directory -Force -Path $work | Out-Null
python "$PSScriptRoot\backup-releases.py" --repo $Repository --out $backup --verify-tool $verifier --zip
if ($LASTEXITCODE -ne 0) { throw 'Предыдущие релизы не удалось сохранить и проверить.' }
$archive = "$backup.zip"
if ((Get-Item -LiteralPath $archive).Length -gt 1900000000) { throw 'Архив требует разбиения перед отправкой в recovery repository.' }
$archiveTag = 'archive-' + [DateTime]::UtcNow.ToString('yyyyMMddTHHmmssZ')
Gh -GhArgs @('release','create',$archiveTag,'--repo',$RecoveryRepository,'--title',"Editor Helper recovery $archiveTag",'--notes','Verified archive of previous releases. Keep for recovery.',$archive,"$archive.sha256")
$remoteBackup = Join-Path $work 'recovery-download'
Gh -GhArgs @('release','download',$archiveTag,'--repo',$RecoveryRepository,'--dir',$remoteBackup,'--pattern','previous-releases.zip')
if ((Get-FileHash -LiteralPath (Join-Path $remoteBackup 'previous-releases.zip')).Hash -ne (Get-FileHash -LiteralPath $archive).Hash) { throw 'Независимая копия recovery archive не прошла проверку.' }

$artifacts = @($installer, "$installer.sha256", "$installer.sig", (Join-Path $PreparedDir 'release-manifest.json'))
$create = @('release','create',$tag,'--repo',$Repository,'--draft','--target',$manifest.sourceCommit,'--title',"Editor Helper $version",'--notes-file',$NotesFile) + $artifacts
Gh -GhArgs $create
$download = Join-Path $work 'draft-download'
Gh -GhArgs @('release','download',$tag,'--repo',$Repository,'--dir',$download,'--pattern','*')
foreach ($file in $expected) {
  if ((Get-FileHash -LiteralPath (Join-Path $download $file)).Hash -ne (Get-FileHash -LiteralPath (Join-Path $PreparedDir $file)).Hash) { throw 'Загрузка draft не совпала с подготовленным артефактом.' }
}
Gh -GhArgs @('release','edit',$tag,'--repo',$Repository,'--draft=false','--latest')
$url = "https://github.com/$Repository/releases/download/$tag/$name"
Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile (Join-Path $work $name) -TimeoutSec 300 | Out-Null
if ((Get-FileHash -LiteralPath (Join-Path $work $name)).Hash -ne (Get-FileHash -LiteralPath $installer).Hash) { throw 'Публичная загрузка не прошла SHA-256; релиз уже опубликован, требуется ручная проверка.' }
try {
  $null = Invoke-RestMethod -Uri "$base/admin/api/updates/stable/stable" -Method Post -Headers $headers -ContentType 'application/json' -Body (@{version=$version}|ConvertTo-Json) -TimeoutSec 30
  $check = Invoke-RestMethod -Uri "$base/admin/api/updates/stable/installer-check" -Method Post -Headers $headers -TimeoutSec 600
  $sum = (Get-FileHash -LiteralPath $installer -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($check.version -ne $version -or $check.sha256 -ne $sum -or -not $check.signatureVerified) { throw 'Stable backend mismatch' }
} catch { throw 'Релиз опубликован, но серверная проверка Stable не завершена. Сохранённые релизы не удалены; проверьте сервер вручную.' }
Write-Output "PUBLISHED: $url"
Write-Output 'Backend кнопки бота проверен без отправки сообщений. Реальный /start и отправку документа проверьте отдельно после разрешённого деплоя.'
