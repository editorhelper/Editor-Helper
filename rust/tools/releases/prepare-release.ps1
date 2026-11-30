# Только подготовка: этот скрипт не обращается к GitHub для записи и не делает deploy.
param(
  [ValidateSet('stable','beta')][string]$Channel = 'stable',
  [string]$Version = '',
  [string]$SigningKeyPath = '',
  [string]$OutputDir = '',
  [string]$ApiBaseUrl = 'https://80.47.238.32',
  [switch]$CiChecksPassed
)
$ErrorActionPreference = 'Stop'
$rust = (Resolve-Path "$PSScriptRoot\..\..").Path
$repo = (Resolve-Path "$rust\..").Path
if (-not $OutputDir) { $OutputDir = Join-Path $rust 'dist\prepared' }
$OutputDir = [IO.Path]::GetFullPath($OutputDir)
# До долгих проверок: подготовка идёт из исходников и не пишет в установленную программу
. "$rust\tools\dev-guard.ps1"
Assert-EhSourceTree $rust
Assert-EhNotInstalledPath $OutputDir 'Папка подготовки выпуска'
$toml =Get-Content "$rust\crates\eh-app\Cargo.toml" -Raw -Encoding UTF8
if ($toml -notmatch '(?m)^version = "([^"]+)"') { throw 'Версия приложения отсутствует' }
$productVersion = $Matches[1]
if (-not $Version) { $Version = $productVersion }
if ($Version -ne $productVersion) { throw 'Версия должна совпадать с eh-app/Cargo.toml' }
if ($Channel -eq 'stable' -and $Version -notmatch '^\d+\.\d+\.\d+$') { throw 'Stable не может быть prerelease' }
foreach ($crate in 'eh-setup','eh-updater') {
  $text = Get-Content "$rust\crates\$crate\Cargo.toml" -Raw -Encoding UTF8
  if ($text -notmatch ('(?m)^version = "' + [regex]::Escape($Version) + '"')) { throw "Версия $crate не совпадает" }
}
if (-not $SigningKeyPath -and -not $env:EH_UPDATE_SIGNING_KEY) { throw 'Нужен настроенный ключ EHUPD1; неподписанный релиз не готовится.' }
if ($CiChecksPassed -and $env:CI -ne 'true') { throw 'CiChecksPassed разрешён только после обязательных CI jobs.' }
. "$rust\env.ps1"
function Run($label, [scriptblock]$body) {
  Write-Output "== $label"
  & $body
  if ($LASTEXITCODE -ne 0) { throw "$label завершилось с ошибкой" }
}
Push-Location $rust
$previousApi = $env:EH_DEFAULT_API_BASE_URL
try {
  $env:EH_DEFAULT_API_BASE_URL = $ApiBaseUrl
  if (-not $CiChecksPassed) { Run 'Release gate' { powershell -NoProfile -File "$rust\tools\release-gate.ps1" } }
  Run 'Release build' { cargo build --locked --release -p eh-app -p eh-setup -p eh-updater }
  Run 'Verifier build' { cargo build --locked --release -p eh-client --example verify_update }
  # Все проверки уже пройдены выше либо в jobs, от которых зависит подготовка в CI.
  Run 'Signed distribution' { powershell -NoProfile -File "$rust\tools\setup\make-dist.ps1" -NoBuild -OutputDir $OutputDir -ApiBaseUrl $ApiBaseUrl -SigningKeyPath $SigningKeyPath -SkipSecurityGate 'Checks completed by prepare-release / required CI jobs' }
  $installer = Join-Path $OutputDir "EditorHelper-Setup-$Version.exe"
  Run 'EHUPD1 verification' { & "$rust\target\release\examples\verify_update.exe" $installer $Version }
  $report = Join-Path $OutputDir ('installer-test-' + [Guid]::NewGuid().ToString('N'))
  Run 'Isolated installer test' { powershell -NoProfile -File "$PSScriptRoot\test-installer.ps1" -Installer $installer -ExpectedVersion $Version -ReportDir $report }
  $commit = (git -C $repo rev-parse HEAD).Trim()
  $dirty = [bool](git -C $repo status --porcelain)
  $files = @()
  foreach ($path in @($installer, "$installer.sha256", "$installer.sig")) {
    $files += @{name=(Split-Path $path -Leaf);sha256=(Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant();size=(Get-Item -LiteralPath $path).Length}
  }
  @{version=$Version;channel=$Channel;sourceCommit=$commit;sourceDirty=$dirty;preparedAt=[DateTime]::UtcNow.ToString('o');signature='EHUPD1 verified';installerTest='passed';files=$files} |
    ConvertTo-Json -Depth 8 | Set-Content -LiteralPath (Join-Path $OutputDir 'release-manifest.json') -Encoding UTF8
  Write-Output "PREPARED ONLY: $OutputDir"
} finally { $env:EH_DEFAULT_API_BASE_URL = $previousApi; Pop-Location }
