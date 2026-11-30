# Проверка совместимости C#- и Rust-сервера на одних и тех же данных.
#
# 1. C#-сервер создаёт пользователей, сессии, избранное и владельца.
# 2. Rust-сервер на той же папке данных: старые сессии работают, каталог совпадает
#    байт в байт (после нормализации), владелец создаёт карточку.
# 3. Снова C#-сервер: сессии и карточка, созданные Rust, видны и работают (откат).
# 4. Оба сервера параллельно на копиях данных: ответы на ошибочные запросы совпадают.
#
# Запуск: powershell -File compat.ps1   (нужны собранные C#- и Rust-серверы)

param(
    [string]$CsExe = "$PSScriptRoot\..\..\..\Editor Helper Server\EditorHelper.Server\bin\Release\net8.0\EditorHelper.Server.exe",
    [string]$RsExe = "$PSScriptRoot\..\..\target\release\editor-helper-server.exe",
    [string]$Work = "$env:TEMP\eh-compat"
)

$ErrorActionPreference = 'Stop'
$failures = New-Object System.Collections.Generic.List[string]
$checks = 0
function Check([string]$name, [bool]$ok, [string]$detail = '') {
    $script:checks++
    if ($ok) { Write-Output "ok   $name" } else { Write-Output "FAIL $name  $detail"; $script:failures.Add($name) }
}

if (Test-Path $Work) { Remove-Item $Work -Recurse -Force }
New-Item -ItemType Directory -Force "$Work\data" | Out-Null
Copy-Item "$PSScriptRoot\..\..\crates\eh-server\tests\data\catalog-csharp.json" "$Work\data\catalog.json"

function Start-Server([string]$exe, [string]$data, [int]$port) {
    $env:EDITORHELPER_DATA_DIR = $data
    $env:EDITORHELPER_PORT = "$port"
    $env:ASPNETCORE_ENVIRONMENT = 'Development'
    $env:EDITORHELPER_ENABLE_DEV_LOGIN = 'true'
    $env:EDITORHELPER_ALLOW_LEGACY_ADMIN_TOKEN = 'true'
    $env:EDITORHELPER_RATE_LIMITING = 'false'
    $env:EDITORHELPER_PUBLIC_URL = 'http://compat.local'
    $env:TELEGRAM_BOT_TOKEN = ''
    $env:RUST_LOG = 'warn'
    $p = Start-Process -FilePath $exe -WorkingDirectory (Split-Path $exe) -WindowStyle Hidden -PassThru -RedirectStandardOutput "$Work\$port.out.log" -RedirectStandardError "$Work\$port.err.log"
    for ($i = 0; $i -lt 100; $i++) {
        try { if ((Call $port GET '/api/v1/health').Status -eq 200) { return $p } } catch { Start-Sleep -Milliseconds 200 }
    }
    throw "Сервер $exe не поднялся на порту $port"
}

function Stop-Server($p) { if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force; $p.WaitForExit(5000) | Out-Null } }

Add-Type -AssemblyName System.Net.Http
$script:http = New-Object System.Net.Http.HttpClient
$script:http.Timeout = [TimeSpan]::FromSeconds(30)

function Call([int]$port, [string]$method, [string]$path, $body = $null, [string]$token = $null, [hashtable]$headers = @{}) {
    $req = New-Object System.Net.Http.HttpRequestMessage([System.Net.Http.HttpMethod]::new($method), "http://127.0.0.1:$port$path")
    if ($token) { $req.Headers.TryAddWithoutValidation('Authorization', "Bearer $token") | Out-Null }
    foreach ($k in $headers.Keys) { $req.Headers.TryAddWithoutValidation($k, $headers[$k]) | Out-Null }
    if ($null -ne $body) {
        $req.Content = New-Object System.Net.Http.StringContent(($body | ConvertTo-Json -Depth 20 -Compress), [Text.Encoding]::UTF8, 'application/json')
    }
    $resp = $script:http.SendAsync($req).GetAwaiter().GetResult()
    $text = [Text.Encoding]::UTF8.GetString($resp.Content.ReadAsByteArrayAsync().GetAwaiter().GetResult())
    return [pscustomobject]@{ Status = [int]$resp.StatusCode; Text = $text; Json = $(if ($text) { try { $text | ConvertFrom-Json } catch { $null } } else { $null }) }
}
function DevLogin([int]$port, [string]$name) {
    $s = Call $port POST '/api/v1/auth/dev/start' @{ displayName = $name }
    $c = Call $port POST '/api/v1/auth/dev/complete' @{ requestId = $s.Json.requestId; code = $s.Json.code }
    return $c.Json.token
}

# Сравнение JSON без учёта порядка ключей
function Canon($value) {
    if ($null -eq $value) { return 'null' }
    if ($value -is [System.Management.Automation.PSCustomObject]) {
        $parts = $value.PSObject.Properties | Sort-Object Name | ForEach-Object { '"' + $_.Name + '":' + (Canon $_.Value) }
        return '{' + ($parts -join ',') + '}'
    }
    if ($value -is [System.Array]) { return '[' + (($value | ForEach-Object { Canon $_ }) -join ',') + ']' }
    if ($value -is [bool]) { return $value.ToString().ToLower() }
    if ($value -is [string]) { return ($value | ConvertTo-Json -Compress) }
    return [string]$value
}

$cs = $null; $rs = $null
try {
    # ------------------------------------------------------------ 1. C#
    $cs = Start-Server $CsExe "$Work\data" 5181
    $adminToken = (Get-Content "$Work\data\admin-token.txt" -Raw).Trim()
    $boot = Call 5181 POST '/api/v1/auth/dev/bootstrap-owner' @{ displayName = 'Boss' } -headers @{ 'X-Admin-Token' = $adminToken }
    Check 'C#: владелец создан' ($boot.Status -eq 201) $boot.Text
    $alice = DevLogin 5181 'Alice'
    $boss = DevLogin 5181 'Boss'
    Check 'C#: вход Alice' ([bool]$alice)
    Call 5181 PUT '/api/v1/me/favorites/ae-motion-tools-v2' -token $alice | Out-Null
    $csCatalog = Call 5181 GET '/api/v1/catalog'
    $csResource = Call 5181 GET '/api/v1/resources/motion-tools'
    $csAdminList = Call 5181 GET '/admin/api/resources' -token $boss
    Check 'C#: админка доступна владельцу' ($csAdminList.Status -eq 200) $csAdminList.Text
    Stop-Server $cs; $cs = $null

    # ------------------------------------------------------------ 2. Rust на тех же данных
    $rs = Start-Server $RsExe "$Work\data" 5182
    $s = Call 5182 GET '/api/v1/auth/session' -token $alice
    Check 'Rust принимает сессию, выданную C#' ($s.Status -eq 200 -and $s.Json.displayName -eq 'Alice') $s.Text
    $f = Call 5182 GET '/api/v1/me/favorites' -token $alice
    Check 'Rust видит избранное из C#' ($f.Text -eq '["ae-motion-tools-v2"]') $f.Text
    $rsCatalog = Call 5182 GET '/api/v1/catalog'
    Check 'Каталог совпадает с C#' ((Canon $rsCatalog.Json) -eq (Canon $csCatalog.Json)) ''
    if ((Canon $rsCatalog.Json) -ne (Canon $csCatalog.Json)) { (Canon $csCatalog.Json) | Out-File "$Work\catalog-cs.txt"; (Canon $rsCatalog.Json) | Out-File "$Work\catalog-rs.txt" }
    $rsResource = Call 5182 GET '/api/v1/resources/motion-tools'
    Check 'Карточка совпадает с C#' ((Canon $rsResource.Json) -eq (Canon $csResource.Json))
    $rsAdminList = Call 5182 GET '/admin/api/resources' -token $boss
    Check 'Rust: владелец из C# остаётся владельцем' ($rsAdminList.Status -eq 200) $rsAdminList.Text
    Check 'Админ-список совпадает с C#' ((Canon $rsAdminList.Json) -eq (Canon $csAdminList.Json))
    if ((Canon $rsAdminList.Json) -ne (Canon $csAdminList.Json)) { (Canon $csAdminList.Json) | Out-File "$Work\admin-cs.txt"; (Canon $rsAdminList.Json) | Out-File "$Work\admin-rs.txt" }
    $bob = DevLogin 5182 'Bob'
    Call 5182 PUT '/api/v1/me/favorites/auto-backup' -token $bob | Out-Null
    $card = Call 5182 POST '/admin/api/resources' @{ title = 'Rust Card'; application = 'Premiere Pro'; type = 'Template'; tags = @('a', 'b'); links = @(@{ label = 'Сайт'; url = 'https://example.com' }) } -token $boss
    Check 'Rust: карточка создана' ($card.Status -eq 201) $card.Text
    $rsCard = Call 5182 GET "/admin/api/resources/$($card.Json.id)" -token $boss
    Stop-Server $rs; $rs = $null

    # ------------------------------------------------------------ 3. откат на C#
    $cs = Start-Server $CsExe "$Work\data" 5181
    $s = Call 5181 GET '/api/v1/auth/session' -token $bob
    Check 'C# принимает сессию, выданную Rust' ($s.Status -eq 200 -and $s.Json.displayName -eq 'Bob') $s.Text
    $f = Call 5181 GET '/api/v1/me/favorites' -token $bob
    Check 'C# видит избранное из Rust' ($f.Text -eq '["auto-backup"]') $f.Text
    $csCard = Call 5181 GET "/admin/api/resources/$($card.Json.id)" -token $boss
    Check 'C# читает карточку, созданную Rust' ($csCard.Status -eq 200) $csCard.Text
    Check 'Карточка Rust одинакова в обоих серверах' ((Canon $csCard.Json) -eq (Canon $rsCard.Json))
    if ((Canon $csCard.Json) -ne (Canon $rsCard.Json)) { (Canon $csCard.Json) | Out-File "$Work\card-cs.txt"; (Canon $rsCard.Json) | Out-File "$Work\card-rs.txt" }
    $upd = Call 5181 PUT "/admin/api/resources/$($card.Json.id)" @{ title = 'Rust Card'; application = 'Premiere Pro'; type = 'Template'; description = 'изменено в C#' } -token $boss
    Check 'C# правит карточку Rust' ($upd.Status -eq 200) $upd.Text
    $audit = Call 5181 GET '/admin/api/audit' -token $boss
    Check 'Журнал аудита общий' (@($audit.Json | Where-Object { $_.action -eq 'admin.post' }).Count -ge 1) ''
    Stop-Server $cs; $cs = $null

    # ------------------------------------------------------------ 4. одинаковые ответы на ошибки
    Copy-Item "$Work\data" "$Work\data-cs" -Recurse
    Copy-Item "$Work\data" "$Work\data-rs" -Recurse
    $cs = Start-Server $CsExe "$Work\data-cs" 5181
    $rs = Start-Server $RsExe "$Work\data-rs" 5182
    $cases = @(
        @('GET', '/api/v1/resources/nope', $null, $null),
        @('GET', '/api/v1/resources/nope/download', $null, $null),
        @('GET', '/api/v1/auth/session', $null, $null),
        @('POST', '/api/v1/auth/telegram/start', @{ deviceId = 'device-0123456789abcdef' }, $null),
        @('GET', '/api/v1/auth/telegram/status/abc', $null, $null),
        @('PUT', '/api/v1/me/favorites/bad%20id', $null, 'alice'),
        @('GET', '/api/v1/updates/check', $null, 'alice'),
        @('GET', '/admin/api/resources', $null, 'alice'),
        @('GET', '/admin/api/resources', $null, $null),
        @('POST', '/admin/api/resources', @{ title = 'x'; application = 'Blender' }, 'boss'),
        @('POST', '/admin/api/resources', @{ title = ' '; application = 'Photoshop' }, 'boss'),
        @('POST', '/admin/api/resources', @{ title = 'x'; application = 'Photoshop'; type = 'Weird' }, 'boss'),
        @('POST', '/admin/api/resources', @{ title = 'x'; application = 'Photoshop'; links = @(@{ label = 'a'; url = 'http://127.0.0.1/' }) }, 'boss'),
        @('POST', '/admin/api/resources', @{ title = 'Motion Tools Pro'; application = 'After Effects'; slug = 'motion-tools' }, 'boss'),
        @('POST', '/admin/api/resources', @{ title = 'x'; application = 'Photoshop'; status = 'scheduled' }, 'boss'),
        @('POST', '/admin/api/resources', @{ title = 'x'; application = 'Photoshop'; status = 'weird' }, 'boss'),
        @('POST', '/admin/api/resources', @{ title = 'x'; application = 'Photoshop'; packages = @(@{ postUrl = 'https://t.me/c/1/2'; mode = 'zip' }) }, 'boss'),
        @('POST', '/admin/api/resources', @{ title = 'x'; application = 'Photoshop'; packages = @(@{ postUrl = 'https://t.me/c/1/2'; installerPath = '../x.exe' }) }, 'boss'),
        @('POST', '/admin/api/resources', @{ title = 'x'; application = 'Photoshop'; source = @{ kind = 'ftp' } }, 'boss'),
        @('POST', '/admin/api/resources/nope/publish', $null, 'boss'),
        @('POST', '/admin/api/trash/nope.json/restore', $null, 'boss'),
        @('PUT', '/admin/api/users/999/beta', @{ allowed = $true }, 'boss'),
        @('PUT', '/admin/api/users/1/role', @{ role = 'Owner' }, 'boss'),
        @('PUT', '/admin/api/users/1/role', @{ role = 'nope' }, 'boss'),
        @('GET', '/api/v1/resources/motion-tools/files/0', $null, 'alice'),
        @('GET', '/api/v1/resources/motion-tools/files/0', $null, $null),
        @('GET', '/admin/api/resources/nope', $null, 'boss'),
        @('POST', '/admin/api/telegram/resolve-post', @{ postUrl = 'nope' }, 'boss'),
        @('POST', '/admin/api/telegram/check-link', @{ url = 'nope' }, 'boss'),
        @('GET', '/admin/api/telegram/status', $null, 'boss'),
        @('POST', '/admin/api/files/check-external', @{ url = 'http://10.0.0.1/a' }, 'boss'),
        @('GET', '/api/v1/health', $null, $null)
    )
    foreach ($c in $cases) {
        $tok = $null
        if ($c[3] -eq 'alice') { $tok = $alice }
        if ($c[3] -eq 'boss') { $tok = $boss }
        $a = Call 5181 $c[0] $c[1] $c[2] $tok
        $b = Call 5182 $c[0] $c[1] $c[2] $tok
        $same = ($a.Status -eq $b.Status) -and ((Canon $a.Json) -eq (Canon $b.Json))
        Check "одинаковый ответ: $($c[0]) $($c[1]) [$($c[3])]" $same "C#: $($a.Status) $($a.Text) | Rust: $($b.Status) $($b.Text)"
    }
}
finally {
    Stop-Server $cs
    Stop-Server $rs
}

Write-Output ""
Write-Output "Проверок: $checks, провалено: $($failures.Count)"
if ($failures.Count -gt 0) { exit 1 }
