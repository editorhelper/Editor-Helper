# Универсальный онлайн-установщик и будущие версии: один и тот же EditorHelper_Setup.exe
# ставит 1.0.0, после «выхода» 1.0.1 — уже её, после 1.1.0 и беты 1.2.0-beta.1 — 1.1.0.
# Подменённый файл и подпись чужим ключом не устанавливаются.
#
# Всё на localhost: поддельный GitHub (fake_github.py), одноразовый тестовый ключ подписи
# (боевой ключ не используется), установщик собирается с признаком test-release-key в
# отдельную папку target\test-online-key — обычная сборка и дистрибутив не меняются.
# Тестовые HKCU-ключи, папки и профили создаются заново и удаляются в конце.
#
#   powershell -File tools\releases\test-online-future.ps1 -FullInstaller dist\EditorHelper-Setup-1.0.0.exe
param(
  [Parameter(Mandatory=$true)][string]$FullInstaller,
  [string]$ReportDir = ''
)
$ErrorActionPreference = 'Stop'
$rust = (Resolve-Path "$PSScriptRoot\..\..").Path
$FullInstaller = (Resolve-Path -LiteralPath $FullInstaller).Path
if (-not $ReportDir) { $ReportDir = Join-Path $env:TEMP ('eh-online-future-' + [Guid]::NewGuid().ToString('N')) }
if (Test-Path -LiteralPath $ReportDir) { throw 'Нужна новая пустая папка отчёта.' }
$root = [IO.Path]::GetFullPath($ReportDir)
New-Item -ItemType Directory -Path $root | Out-Null

# 1. Одноразовые ключи: тестовый (ему доверяет тестовая сборка) и чужой
$openssl = @("$env:ProgramFiles\Git\mingw64\bin\openssl.exe", "$env:ProgramFiles\Git\usr\bin\openssl.exe") | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $openssl) { throw 'Нужен openssl (входит в Git для Windows).' }
$keys = Join-Path $root 'keys'
New-Item -ItemType Directory -Path $keys | Out-Null
foreach ($k in 'test', 'stranger') {
  & $openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out (Join-Path $keys "$k-private.pem") 2>$null
  & $openssl pkey -in (Join-Path $keys "$k-private.pem") -pubout -out (Join-Path $keys "$k-public.pem") 2>$null
  if ($LASTEXITCODE -ne 0) { throw "Не удалось создать ключ $k" }
}

# 2. Установщик с доверием к тестовому ключу — в отдельной папке сборки
Push-Location $rust
try {
  . "$rust\env.ps1"
  $env:EH_TEST_RELEASE_PUBKEY = (Get-Content -LiteralPath (Join-Path $keys 'test-public.pem') -Raw).Trim()
  $testTarget = Join-Path $rust 'target\test-online-key'
  cmd /c "cargo build --release -p eh-setup --features test-release-key --target-dir `"$testTarget`" > `"$root\build.log`" 2>&1"
  if ($LASTEXITCODE -ne 0) { throw "Сборка тестового установщика не удалась, см. $root\build.log" }
} finally {
  Remove-Item Env:EH_TEST_RELEASE_PUBKEY -ErrorAction SilentlyContinue
  Pop-Location
}
$bootstrapper = Join-Path $root 'EditorHelper_Setup.exe'
Copy-Item -LiteralPath (Join-Path $testTarget 'release\EditorHelperSetup.exe') $bootstrapper
$pack = Join-Path $rust 'target\release\eh-pack.exe'
if (-not (Test-Path $pack)) { $pack = Join-Path $testTarget 'release\eh-pack.exe' }

# 3. Поддельный GitHub: каждая «версия» — тот же полный установщик под своим именем,
#    подписанный тестовым ключом (подпись покрывает версию, сумму и имя файла)
$gh = Join-Path $root 'github'
$assets = Join-Path $gh 'assets'
New-Item -ItemType Directory -Force -Path $assets | Out-Null
$port = Get-Random -Minimum 20000 -Maximum 40000
function Publish-Version($version, $key = 'test') {
  $name = "EditorHelper-Setup-$version.exe"
  $file = Join-Path $assets $name
  Copy-Item -LiteralPath $FullInstaller $file -Force
  $hash = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant()
  [IO.File]::WriteAllText("$file.sha256", "$hash  $name`n")
  & $pack sign $file $version "$file.sig" --key (Join-Path $keys "$key-private.pem") | Out-Null
  if ($LASTEXITCODE -ne 0) { throw "Подпись $version не удалась" }
  $asset = { param($n) @{ name = $n; size = (Get-Item -LiteralPath (Join-Path $assets $n)).Length; browser_download_url = "http://127.0.0.1:$port/asset/$n" } }
  @{ tag_name = "v$version"; draft = $false; prerelease = ($version -like '*-*'); assets = @((& $asset $name), (& $asset "$name.sha256"), (& $asset "$name.sig")) }
}
function Set-Releases($list) {
  [IO.File]::WriteAllText((Join-Path $gh 'releases-Editor-Helper.json'), (ConvertTo-Json -InputObject @($list) -Depth 6))
}
$server = Start-Process -FilePath python -ArgumentList @('-I', "`"$PSScriptRoot\..\rollback\fake_github.py`"", $port, "`"$gh`"") -PassThru -WindowStyle Hidden
Start-Sleep -Milliseconds 800

$names = @('EDITORHELPER_USER_DATA','EH_SETUP_REGISTRY_KEY','EH_SETUP_DESKTOP_DIR','EH_SETUP_PROGRAMS_DIR','EH_SETUP_FOLDER','EH_SETUP_AUTOPILOT','EH_NO_ACTIVATE','EH_RENDERER','EH_SETUP_RELEASES_API')
$previous = @{}
foreach ($n in $names) { $previous[$n] = [Environment]::GetEnvironmentVariable($n, 'Process') }
$regKeys = @()
$checks = @()
function Check($label, $ok) {
  $script:checks += [pscustomobject]@{ name = $label; passed = [bool]$ok }
  if (-not $ok) { throw "Проверка не пройдена: $label" }
  Write-Output "PASS: $label"
}
function Run-Online($case) {
  $dir = Join-Path $root $case
  $script:regKeys += 'Software\EditorHelperTests\future-' + [Guid]::NewGuid().ToString('N')
  $env:EH_SETUP_REGISTRY_KEY = $script:regKeys[-1]
  $env:EDITORHELPER_USER_DATA = Join-Path $dir 'profile'
  $env:EH_SETUP_DESKTOP_DIR = Join-Path $dir 'desktop'
  $env:EH_SETUP_PROGRAMS_DIR = Join-Path $dir 'programs'
  $env:EH_SETUP_FOLDER = Join-Path $dir 'application'
  $env:EH_SETUP_AUTOPILOT = Join-Path $dir 'snapshots'
  $env:EH_SETUP_RELEASES_API = "http://127.0.0.1:$port"
  $env:EH_NO_ACTIVATE = '1'
  $env:EH_RENDERER = 'software'
  $p = Start-Process -FilePath $bootstrapper -PassThru -WindowStyle Hidden
  $null = $p.Handle
  if (-not $p.WaitForExit(180000)) { Stop-Process -Id $p.Id -Force; throw "Истёк срок: $case" }
  $manifest = Join-Path $env:EH_SETUP_FOLDER 'uninstall\install-manifest.json'
  $version = if (Test-Path -LiteralPath $manifest) { (Get-Content -LiteralPath $manifest -Raw -Encoding UTF8 | ConvertFrom-Json).Version } else { $null }
  @{ code = $p.ExitCode; dir = $dir; app = $env:EH_SETUP_FOLDER; version = $version }
}
try {
  $v100 = Publish-Version '1.0.0'
  Set-Releases @($v100)
  $r = Run-Online 'only-1.0.0'
  Check 'Опубликована 1.0.0 — ставится 1.0.0' ($r.code -eq 0 -and $r.version -eq '1.0.0')

  $v101 = Publish-Version '1.0.1'
  Set-Releases @($v101, $v100)
  $r = Run-Online 'after-1.0.1'
  Check 'Тот же установщик после выхода 1.0.1 ставит 1.0.1' ($r.code -eq 0 -and $r.version -eq '1.0.1')

  $v110 = Publish-Version '1.1.0'
  $beta = Publish-Version '1.2.0-beta.1'
  # Порядок в ответе намеренно перемешан: выбор — по номеру версии
  Set-Releases @($v100, $beta, $v110, $v101)
  $r = Run-Online 'after-1.1.0-and-beta'
  Check 'Есть 1.1.0 и бета 1.2.0-beta.1 — ставится 1.1.0, не бета' ($r.code -eq 0 -and $r.version -eq '1.1.0')

  New-Item -ItemType File -Path (Join-Path $gh 'corrupt') | Out-Null
  $r = Run-Online 'corrupt'
  Remove-Item -LiteralPath (Join-Path $gh 'corrupt')
  Check 'Повреждённый файл не установлен' ($r.code -ne 0 -and -not (Test-Path -LiteralPath (Join-Path $r.app 'EditorHelper.exe')))

  $forged = Publish-Version '1.3.0' 'stranger'
  Set-Releases @($forged)
  $r = Run-Online 'foreign-signature'
  Check 'Подпись чужим ключом — установка отклонена' ($r.code -ne 0 -and -not (Test-Path -LiteralPath (Join-Path $r.app 'EditorHelper.exe')))
  Check 'Ошибка показана в окне' (Test-Path -LiteralPath (Join-Path $r.dir 'snapshots\03-error.png'))
} finally {
  $checks | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $root 'checks.json') -Encoding UTF8
  foreach ($n in $names) { [Environment]::SetEnvironmentVariable($n, $previous[$n], 'Process') }
  foreach ($k in $regKeys) { if (Test-Path -LiteralPath ("HKCU:\" + $k)) { Remove-Item -LiteralPath ("HKCU:\" + $k) -Recurse -Force } }
  if ($server -and -not $server.HasExited) { Stop-Process -Id $server.Id -Force }
  # Тестовые ключи больше не нужны; тестовая сборка установщика с ними — тоже
  Remove-Item -LiteralPath $keys -Recurse -Force -ErrorAction SilentlyContinue
  Remove-Item -LiteralPath $bootstrapper -Force -ErrorAction SilentlyContinue
  Remove-Item -LiteralPath (Join-Path $testTarget 'release\EditorHelperSetup.exe') -Force -ErrorAction SilentlyContinue
}
Write-Output "Отчёт и снимки: $root"
