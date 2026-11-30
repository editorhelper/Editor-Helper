# Проверки перед выпуском: без них make-dist не соберёт релиз.
#   - тесты Rust (сервер, общий код, клиент, установщик, обновлятор), включая red team;
#   - cargo clippy: ошибки корректности;
#   - cargo-audit (известные уязвимости) и cargo-deny (лицензии, источники, запреты);
#   - gitleaks: секреты во всей истории git и в отслеживаемых файлах;
#   - ключи подписи релизов и политики в клиентах совпадают с репозиторием;
#   - скрипт веб-админки разбирается.
# Инструменты ищутся в PATH и в папке $env:EH_SEC_TOOLS (gitleaks.exe, cargo-audit.exe,
# cargo-deny.exe). Код выхода 0 — можно выпускать.
#
#   powershell -File tools\release-gate.ps1 [-Quick]
param([switch]$Quick)
$ErrorActionPreference = 'Stop'
$rust = (Resolve-Path "$PSScriptRoot\..").Path
$repo = (Resolve-Path "$rust\..").Path
. "$rust\env.ps1"
$failed = @()

function Tool($name) {
  $c = Get-Command $name -ErrorAction SilentlyContinue
  if ($c) { return $c.Source }
  if ($env:EH_SEC_TOOLS) {
    $hit = Get-ChildItem $env:EH_SEC_TOOLS -Recurse -Filter $name -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($hit) { return $hit.FullName }
  }
  return $null
}

# Итог шага — по коду выхода программы. Вывод в stderr (предупреждения cargo, журнал
# gitleaks) ошибкой не считается: в PowerShell 5.1 он иначе обрывал бы шаг.
function Step($name, [scriptblock]$body) {
  Write-Host "== $name"
  $prev = $ErrorActionPreference
  $ErrorActionPreference = 'Continue'
  $global:LASTEXITCODE = 0
  $code = 0
  try {
    & $body
    $code = $LASTEXITCODE
  } catch {
    Write-Host "   $_"
    $code = -1
  } finally {
    $ErrorActionPreference = $prev
  }
  if ($code -eq 0) { Write-Host '   ok' } else { Write-Host "   FAIL (код $code)"; $script:failed += $name }
}

Push-Location $rust
try {
  Step 'Тесты Rust' {
    $pkgs = if ($Quick) { @('-p', 'eh-shared', '-p', 'eh-updater') } else { @('-p', 'eh-shared', '-p', 'eh-server', '-p', 'eh-client', '-p', 'eh-setup', '-p', 'eh-updater', '-p', 'eh-app', '-p', 'eh-cover') }
    cargo test --locked @pkgs 2>&1 | Where-Object { "$_" -match 'test result|FAILED|panicked|^error' } | ForEach-Object { "   $_" }
  }
  Step 'Clippy (корректность)' {
    cargo clippy --locked -p eh-shared -p eh-server -p eh-client -p eh-updater -p eh-setup -p eh-app -p eh-cover --all-targets -- -D clippy::correctness -D clippy::suspicious 2>&1 | Where-Object { "$_" -match '^error' } | ForEach-Object { "   $_" }
  }
  Step 'cargo-audit' {
    $t = Tool 'cargo-audit.exe'
    if (-not $t) { throw 'cargo-audit не найден (PATH или EH_SEC_TOOLS)' }
    & $t audit --file Cargo.lock --ignore RUSTSEC-2026-0387 2>&1 | Where-Object { "$_" -match 'error|Crate:|ID:|vulnerabilit' } | ForEach-Object { "   $_" }
  }
  Step 'cargo-deny' {
    $t = Tool 'cargo-deny.exe'
    if (-not $t) { throw 'cargo-deny не найден' }
    & $t check advisories bans licenses sources 2>&1 | Where-Object { "$_" -match '^error|ok,' } | ForEach-Object { "   $_" }
  }
} finally { Pop-Location }

Push-Location $repo
try {
  Step 'gitleaks: история git' {
    $t = Tool 'gitleaks.exe'
    if (-not $t) { throw 'gitleaks не найден' }
    & $t git --config .gitleaks.toml --log-opts=--all --redact=100 --no-banner --exit-code 1 . 2>&1 | Where-Object { "$_" -match 'leaks|scanned' } | ForEach-Object { "   $_" }
  }
  Step 'gitleaks: текущее дерево исходников' {
    $t = Tool 'gitleaks.exe'
    if (-not $t) { throw 'gitleaks не найден' }
    # Включаем текущие изменения и новые неигнорируемые файлы, а не старый HEAD.
    $tmp = [IO.Path]::GetFullPath((Join-Path $env:TEMP ('eh-gate-' + [Guid]::NewGuid().ToString('N'))))
    $tempPrefix = [IO.Path]::GetFullPath($env:TEMP).TrimEnd('\') + '\'
    if (-not $tmp.StartsWith($tempPrefix, [StringComparison]::OrdinalIgnoreCase)) { throw 'Unsafe scan folder' }
    New-Item -ItemType Directory -Path $tmp | Out-Null
    foreach ($relative in (git -c core.quotepath=false ls-files --cached --others --exclude-standard)) {
      $source = [IO.Path]::GetFullPath((Join-Path $repo $relative))
      $destination = [IO.Path]::GetFullPath((Join-Path $tmp $relative))
      if (-not $source.StartsWith($repo + '\', [StringComparison]::OrdinalIgnoreCase) -or -not $destination.StartsWith($tmp + '\', [StringComparison]::OrdinalIgnoreCase)) { throw 'Unsafe source path' }
      if (-not (Test-Path -LiteralPath $source -PathType Leaf)) { continue }
      New-Item -ItemType Directory -Force -Path (Split-Path $destination -Parent) | Out-Null
      Copy-Item -LiteralPath $source -Destination $destination
    }
    try { & $t dir --config .gitleaks.toml --redact=100 --no-banner --exit-code 1 $tmp 2>&1 | Where-Object { "$_" -match 'leaks|scanned' } | ForEach-Object { "   $_" } }
    finally { Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue }
  }
  Step 'Ключи подписи' { powershell -NoProfile -File scripts\check-update-key.ps1 | ForEach-Object { "   $_" } }
  Step 'Скрипт веб-админки' { powershell -NoProfile -File scripts\check-admin-js.ps1 | ForEach-Object { "   $_" } }
  Step 'Раздел обновлений админки' { node scripts\admin-updates-smoke.js | Select-Object -Last 1 | ForEach-Object { "   $_" } }
} finally { Pop-Location }

if ($failed.Count) {
  Write-Host "RELEASE GATE: FAIL — $($failed -join '; ')"
  exit 1
}
Write-Host 'RELEASE GATE: PASS'
