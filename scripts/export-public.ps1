# Готовит снимок исходников для публичного репозитория. НИЧЕГО НЕ ПУБЛИКУЕТ.
#
# История git в снимок не попадает: в старых коммитах есть рабочие журналы с личными
# данными и подробностями инфраструктуры. В снимке — только отслеживаемые файлы HEAD без
# внутренних журналов. Затем снимок проверяется: gitleaks (секреты) и поиск личных данных
# (пути профиля пользователя, закрытые ключи, Telegram ID владельца по хешу).
#
#   powershell -File scripts\export-public.ps1 [-OutDir <папка>] [-OwnerIdSha256 <hex>] [-InitGit]
#
# -OwnerIdSha256: SHA-256 Telegram ID владельца (сам ID в команду не пишется), чтобы
#  проверить, что его нет ни в одном файле. -InitGit: новый репозиторий с одним коммитом
#  (без remote; публикация — вручную, после просмотра).
param(
  [string]$OutDir = '',
  [string]$OwnerIdSha256 = '',
  [switch]$InitGit
)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path "$PSScriptRoot\..").Path
if (-not $OutDir) { $OutDir = Join-Path $env:TEMP ("editor-helper-public-" + (Get-Date -Format 'yyyyMMdd-HHmmss')) }
if (Test-Path $OutDir) { throw "папка уже есть: $OutDir" }

# Внутренние рабочие журналы и инструкции агента — не для публичного репозитория
$internal = @('AUTONOMOUS_PROGRESS.md', 'RUST_MIGRATION.md', 'rust/JOURNAL.md', 'CLAUDE.md')

Push-Location $repo
try {
  $dirty = git status --porcelain --untracked-files=no
  if ($dirty) { Write-Warning 'В рабочей копии есть незакоммиченные изменения: в снимок попадёт только HEAD.' }
  $zip = "$OutDir.zip"
  git archive --format=zip -o $zip HEAD
  Expand-Archive $zip $OutDir
  Remove-Item $zip
} finally { Pop-Location }

foreach ($f in $internal) { Remove-Item (Join-Path $OutDir $f) -Force -ErrorAction SilentlyContinue }

# Из соображений безопасности не публикуются: аудиты и списки оставшихся рисков, журналы
# проверок production, планы восстановления и очистки, скрипты деплоя и мониторинга
# сервера, инструкции агентов. Из docs остаются описание архитектуры и самостоятельного
# развёртывания.
$internalMore = @('AGENTS.md', 'SECURITY_AUDIT.md', 'rust/tools/deploy', 'rust/tools/monitor', 'Editor Helper Client/.claude')
foreach ($f in $internalMore) { Remove-Item (Join-Path $OutDir $f) -Recurse -Force -ErrorAction SilentlyContinue }
$publicDocs = @(
  'SELF_HOSTING.md', 'RELEASING.md', 'RELEASE_PROCESS.md', 'RELEASE_NOTES.md',
  'project-analysis/PROJECT_OVERVIEW.md', 'project-analysis/ARCHITECTURE.md', 'project-analysis/CLIENT.md',
  'project-analysis/SERVER.md', 'project-analysis/DATABASE.md', 'project-analysis/ADMIN_PANEL.md',
  'project-analysis/TELEGRAM_BOT.md', 'project-analysis/INSTALLATION_SYSTEM.md',
  'project-analysis/UPDATE_AND_ROLLBACK.md', 'project-analysis/PERFORMANCE.md', 'project-analysis/DEVELOPMENT_GUIDE.md'
) | ForEach-Object { [IO.Path]::GetFullPath((Join-Path (Join-Path $OutDir 'docs') $_)) }
$docsDir = Join-Path $OutDir 'docs'
if (Test-Path $docsDir) {
  Get-ChildItem $docsDir -Recurse -File | Where-Object { $publicDocs -notcontains $_.FullName } | Remove-Item -Force
  Get-ChildItem $docsDir -Recurse -Directory | Sort-Object { $_.FullName.Length } -Descending | Where-Object { -not (Get-ChildItem $_.FullName -Force) } | Remove-Item -Force
}
$files = Get-ChildItem $OutDir -Recurse -File
"снимок: $OutDir ($($files.Count) файлов, $([math]::Round(($files | Measure-Object Length -Sum).Sum / 1MB, 1)) МБ)"

$problems = @()
# 1. Секреты
$gl = Get-Command gitleaks.exe -ErrorAction SilentlyContinue
if (-not $gl -and $env:EH_SEC_TOOLS) { $gl = Get-ChildItem $env:EH_SEC_TOOLS -Recurse -Filter gitleaks.exe | Select-Object -First 1 }
if ($gl) {
  $path = if ($gl.Source) { $gl.Source } else { $gl.FullName }
  $prev = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
  & $path dir --config (Join-Path $repo '.gitleaks.toml') --redact=100 --no-banner --exit-code 1 $OutDir 2>&1 | ForEach-Object { "  gitleaks: $_" }
  $code = $LASTEXITCODE
  $ErrorActionPreference = $prev
  if ($code -ne 0) { $problems += 'gitleaks нашёл секреты' }
} else { $problems += 'gitleaks не найден: секреты не проверены' }

# 2. Личные данные и закрытые ключи (текстовые файлы)
$text = $files | Where-Object { $_.Length -lt 5MB -and $_.Extension -notin '.png', '.jpg', '.ico', '.rar', '.zip', '.7z', '.exe', '.dll', '.ttf', '.otf', '.webp' }
# Сам скрипт проверки содержит образцы, которые ищет
$text = $text | Where-Object { $_.Name -ne 'export-public.ps1' }
$patterns = @(
  # Обезличенные имена из тестов (me, u, user…) — не личные данные
  @{ Name = 'путь профиля пользователя Windows'; Regex = 'C:\\Users\\(?!(Public|Default|me|u|user|username|test|name|example|admin|<[^>]*>|%[^%]*%)\\)[A-Za-z0-9._-]+\\' },
  @{ Name = 'закрытый ключ'; Regex = '-----BEGIN (EC |RSA |OPENSSH )?PRIVATE KEY-----' },
  @{ Name = 'папка ключей владельца'; Regex = '\.editorhelper-keys' }
)
foreach ($p in $patterns) {
  $hits = $text | Select-String -Pattern $p.Regex -List -ErrorAction SilentlyContinue |
    # Строка-проверка формата PEM в тесте подписи — не ключ
    Where-Object { -not ($p.Name -eq 'закрытый ключ' -and $_.Line -match 'starts_with\(') }
  foreach ($h in $hits) { $problems += "$($p.Name): $($h.Path.Substring($OutDir.Length + 1)):$($h.LineNumber)" }
}
if ($OwnerIdSha256) {
  $sha = [Security.Cryptography.SHA256]::Create()
  foreach ($f in $text) {
    foreach ($m in [regex]::Matches((Get-Content $f.FullName -Raw -ErrorAction SilentlyContinue), '(?<!\d)\d{6,12}(?!\d)')) {
      $h = ($sha.ComputeHash([Text.Encoding]::ASCII.GetBytes($m.Value)) | ForEach-Object { $_.ToString('x2') }) -join ''
      if ($h -eq $OwnerIdSha256.ToLower()) { $problems += "Telegram ID владельца: $($f.FullName.Substring($OutDir.Length + 1))"; break }
    }
  }
}

if ($InitGit -and -not $problems) {
  Push-Location $OutDir
  try {
    git init -q -b main
    git add -A
    git -c user.name='Editor Helper' -c user.email='editorhelper@users.noreply.github.com' commit -q -m 'Editor Helper: первый публичный снимок исходников'
    "  git: создан репозиторий с одним коммитом (без remote)"
  } finally { Pop-Location }
}

if ($problems) {
  'ПРОБЛЕМЫ — снимок НЕ готов к публикации:'
  $problems | ForEach-Object { "  - $_" }
  exit 1
}
'снимок прошёл проверки: секретов и личных данных не найдено'
