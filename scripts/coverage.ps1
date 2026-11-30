# Покрытие критичного кода безопасности: обновления, подписи, права, установщик.
# Запускает три набора тестов под dotnet-coverage (dotnet tool install -g dotnet-coverage),
# объединяет отчёты и считает долю покрытых строк по списку файлов (и методов IdentityStore).
#
#   ./scripts/coverage.ps1 [-Threshold 90]
#
# Выходит с кодом 1, если общее покрытие критичного кода ниже порога.

param([int]$Threshold = 90)

$ErrorActionPreference = 'Stop'
$root = Resolve-Path (Join-Path $PSScriptRoot '..')
$work = Join-Path ([IO.Path]::GetTempPath()) ('eh-coverage-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory $work | Out-Null

$suites = @(
    @{ Name = 'client'; Project = 'Editor Helper Client\tests\EditorHelper.Tests' },
    @{ Name = 'server'; Project = 'Editor Helper Server\tests\EditorHelper.Server.Tests' },
    @{ Name = 'setup';  Project = 'Setup\tests\EditorHelper.Setup.Tests' }
)

foreach ($s in $suites) {
    $project = Join-Path $root $s.Project
    # Нужны PDB: в Release клиент и установщик собираются без символов, и строки не видны
    dotnet build $project -c Debug -p:DebugType=portable --nologo -v q | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "build failed: $($s.Name)" }
    $out = Join-Path $work ($s.Name + '.cobertura.xml')
    dotnet-coverage collect -f cobertura -o $out dotnet run -c Debug --no-build --project $project | Out-Host
    if (-not (Test-Path $out)) { throw "no coverage report for $($s.Name)" }
}

# Критичные файлы целиком (путь заканчивается на указанное)
$files = @(
    'Shared\SemVer.cs', 'Shared\UpdateSignature.cs',
    'Services\UpdateService.cs', 'Services\SecureUrl.cs', 'Services\UpdateLauncher.cs',
    'Api\UpdateEndpoints.cs', 'Api\RateLimitingMiddleware.cs', 'Api\RateLimiter.cs',
    'Sources\SsrfGuard.cs',
    'Logic\InstallEngine.cs', 'Logic\UninstallEngine.cs', 'Logic\InstallManifest.cs',
    'Logic\PathSafe.cs', 'Logic\SystemRequirements.cs', 'Logic\SetupArguments.cs'
)

# Критичные методы IdentityStore: права и сессии (остальной файл про Telegram-вход и роли)
$identityMethods = @('AuthenticateAsync', 'ChangeBetaAccessAsync', 'ChangeRoleAsync', 'SetBlockedAsync',
                     'RevokeSessionAsync', 'RevokeAllSessionsAsync', 'AddAuditAsync', 'CreateSessionAsync')

$hits = @{}   # "file|line" -> максимум попаданий
function Add-Line($key, $count) {
    if (-not $hits.ContainsKey($key) -or $hits[$key] -lt $count) { $hits[$key] = $count }
}

foreach ($report in Get-ChildItem $work -Filter *.cobertura.xml) {
    [xml]$xml = Get-Content $report.FullName -Raw
    foreach ($class in $xml.SelectNodes('//class')) {
        $file = $class.filename -replace '/', '\'
        $label = $null

        foreach ($f in $files) { if ($file.EndsWith($f, 'OrdinalIgnoreCase')) { $label = $f } }

        if (-not $label -and $file.EndsWith('Auth\IdentityStore.cs', 'OrdinalIgnoreCase')) {
            foreach ($m in $identityMethods) {
                if ($class.name -like "*<$m>*" -or ($class.SelectNodes('methods/method') | Where-Object { $_.name -eq $m })) {
                    $label = 'IdentityStore.' + $m
                }
            }
        }
        if (-not $label) { continue }

        # Для IdentityStore берём строки только подходящих методов/state machine
        foreach ($line in $class.SelectNodes('lines/line')) {
            Add-Line "$label|$($line.number)" ([int]$line.hits)
        }
    }
}

$rows = $hits.GetEnumerator() | ForEach-Object {
    $parts = $_.Key -split '\|'
    [pscustomobject]@{ Label = $parts[0]; Hit = ($_.Value -gt 0) }
} | Group-Object Label | ForEach-Object {
    $total = $_.Count
    $covered = ($_.Group | Where-Object Hit).Count
    [pscustomobject]@{ File = $_.Name; Lines = $total; Covered = $covered; Percent = [math]::Round(100.0 * $covered / $total, 1) }
} | Sort-Object Percent

$rows | Format-Table -AutoSize | Out-Host

$all = ($rows | Measure-Object Lines -Sum).Sum
$cov = ($rows | Measure-Object Covered -Sum).Sum
$percent = [math]::Round(100.0 * $cov / $all, 1)
Write-Host "Critical code: $cov of $all lines = $percent% (threshold $Threshold%)"

Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
if ($percent -lt $Threshold) { exit 1 }
