# Живая проверка сервера «снаружи», как это делал бы атакующий, знающий исходники.
# Только локально: поднимает СВОЙ экземпляр сервера (Production, временная папка данных,
# без Telegram) на 127.0.0.1 и бьёт по нему обычными HTTP-запросами. Никаких внешних
# адресов, никакой нагрузки сверх проверки лимита (130 запросов).
#
#   powershell -File tools\redteam\probe.ps1
param([string]$Server = '')
$ErrorActionPreference = 'Stop'
$rust = (Resolve-Path "$PSScriptRoot\..\..").Path
if (-not $Server) { $Server = "$rust\target\release\editor-helper-server.exe" }
if (-not (Test-Path $Server)) { throw "нет $Server" }
$port = 5600 + (Get-Random -Maximum 200)
$base = "http://127.0.0.1:$port"
$data = Join-Path $env:TEMP "eh-probe-$(Get-Random)"
New-Item -ItemType Directory -Force $data | Out-Null
$fails = 0
function Check($name, $ok) { if ($ok) { "  ok   $name" } else { "  FAIL $name"; $script:fails++ } }

Add-Type -AssemblyName System.Net.Http
$handler = New-Object System.Net.Http.HttpClientHandler
$handler.AllowAutoRedirect = $false
$http = New-Object System.Net.Http.HttpClient($handler)
function Send($method, $path, $headers = @{}, $body = $null, $type = 'application/json') {
  $req = New-Object System.Net.Http.HttpRequestMessage([System.Net.Http.HttpMethod]::new($method), "$base$path")
  foreach ($k in $headers.Keys) { [void]$req.Headers.TryAddWithoutValidation($k, $headers[$k]) }
  if ($null -ne $body) { $req.Content = New-Object System.Net.Http.StringContent($body, [Text.Encoding]::UTF8, $type) }
  $res = $http.SendAsync($req).GetAwaiter().GetResult()
  $text = $res.Content.ReadAsStringAsync().GetAwaiter().GetResult()
  $h = @{}
  foreach ($x in $res.Headers) { $h[$x.Key.ToLower()] = ($x.Value -join ',') }
  foreach ($x in $res.Content.Headers) { $h[$x.Key.ToLower()] = ($x.Value -join ',') }
  [pscustomobject]@{ Code = [int]$res.StatusCode; Body = $text; H = $h }
}

$envs = @{ ASPNETCORE_ENVIRONMENT = 'Production'; EDITORHELPER_DATA_DIR = $data; EDITORHELPER_PORT = "$port"; EDITORHELPER_LISTEN = '127.0.0.1'; TELEGRAM_USE_POLLING = 'false'; EDITORHELPER_RATE_LIMIT_PER_MINUTE = '120' }
foreach ($k in $envs.Keys) { Set-Item "env:$k" $envs[$k] }
$p = Start-Process $Server -WindowStyle Hidden -PassThru -RedirectStandardOutput "$data\out.log" -RedirectStandardError "$data\err.log"
foreach ($k in $envs.Keys) { Remove-Item "env:$k" }
try {
  $up = $false
  for ($i = 0; $i -lt 60 -and -not $up; $i++) { Start-Sleep -Milliseconds 250; try { $up = (Send GET '/api/v1/health').Code -eq 200 } catch { } }
  if (-not $up) { throw 'сервер не поднялся' }

  "== заголовки и утечки"
  $r = Send GET '/api/v1/health'
  Check 'health: nosniff, DENY, CSP default-src none, no-referrer' ($r.H['x-content-type-options'] -eq 'nosniff' -and $r.H['x-frame-options'] -eq 'DENY' -and $r.H['content-security-policy'] -match "default-src 'none'" -and $r.H['referrer-policy'] -eq 'no-referrer')
  Check 'health не раскрывает версию сервера и пути' (-not $r.H.ContainsKey('server') -and $r.Body -notmatch 'C:\\|/opt/|token')
  $r = Send POST '/api/v1/auth/telegram/start' @{} '{не json'
  Check "битый JSON: 4xx без трассировки ($($r.Code))" ($r.Code -ge 400 -and $r.Code -lt 500 -and $r.Body -notmatch 'panicked|src[\\/]|at line')

  "== вход и сессии"
  foreach ($t in '', 'null', ('A' * 44), "' OR 1=1 --", 'eyJhbGciOiJub25lIn0.e30.') {
    Check "сессия по поддельному токену «$($t.Substring(0, [Math]::Min(12, $t.Length)))» — 401" ((Send GET '/api/v1/auth/session' @{ Authorization = "Bearer $t" }).Code -eq 401)
  }
  Check 'вход для разработки закрыт в Production (404)' ((Send POST '/api/v1/auth/dev/start' @{} '{"displayName":"x"}').Code -eq 404)
  Check 'создание владельца закрыто (404)' ((Send POST '/api/v1/auth/dev/bootstrap-owner' @{} '{"displayName":"x"}').Code -eq 404)
  $token = (Get-Content "$data\admin-token.txt" -Raw).Trim()
  Check 'статичный токен админки в Production не работает (401)' ((Send GET '/admin/api/resources' @{ 'X-Admin-Token' = $token }).Code -eq 401)
  Check 'завершить вход без подтверждения нельзя (401)' ((Send POST '/api/v1/auth/telegram/complete' @{} ('{"requestId":"' + ('0' * 32) + '","deviceId":"probe-device-0123456789"}')).Code -eq 401)

  "== админка и обновления без прав"
  foreach ($path in '/admin/api/resources', '/admin/api/users', '/admin/api/audit', '/admin/api/updates', '/admin/api/autoimport') {
    Check "GET $path без входа — 401" ((Send GET $path).Code -eq 401)
  }
  foreach ($path in '/admin/api/updates/beta/rollback/all', '/admin/api/updates/stable/pause', '/admin/api/users/1/role') {
    $m = if ($path -like '*/role') { 'PUT' } else { 'POST' }
    Check "$m $path без входа — 401" ((Send $m $path @{ 'X-Role' = 'Owner'; 'X-Forwarded-For' = '127.0.0.1' } '{"confirm":"1.0.0","role":"Owner"}').Code -eq 401)
  }
  Check 'политика обновлений без входа — 401' ((Send GET '/api/v1/updates/policy?channel=beta').Code -eq 401)
  Check 'скачивание обновления без входа — 401' ((Send GET '/api/v1/updates/download?channel=stable&tag=v1.0.0').Code -eq 401)

  "== файлы и пути"
  foreach ($id in '..%2F..%2Fidentity.db', '%2e%2e%2fsecrets.json', '..\admin-token.txt', '....//....//identity.db') {
    $r = Send GET "/api/v1/resources/$id/download"
    Check "выход из каталога через «$id» не работает ($($r.Code))" ($r.Code -in 401, 404 -and $r.Body -notmatch 'Owner|token_hash|CREATE TABLE')
    $r = Send GET "/api/v1/resources/$id/banner"
    Check "обложка по «$id» — 404" ($r.Code -eq 404)
  }
  Check 'файл версии без входа — 401' ((Send GET '/api/v1/resources/x/files/0').Code -eq 401)

  "== лимиты"
  $big = '{"displayName":"' + ('x' * 300000) + '"}'
  Check 'JSON больше 256 КБ — 413' ((Send POST '/api/v1/auth/telegram/start' @{} $big).Code -eq 413)
  $codes = 1..130 | ForEach-Object { (Send GET '/api/v1/catalog' @{ 'X-Forwarded-For' = "10.0.0.$_" }).Code }
  Check "лимит частоты срабатывает, подмена X-Forwarded-For его не обходит ($(@($codes | Where-Object { $_ -eq 429 }).Count) × 429)" (@($codes | Where-Object { $_ -eq 429 }).Count -gt 0)

  "== журнал сервера"
  $log = (Get-Content "$data\out.log", "$data\err.log" -Raw -ErrorAction SilentlyContinue) -join "`n"
  Check 'в журнале нет токена админки и Bearer-токенов' ($log -notmatch [regex]::Escape($token) -and $log -notmatch 'Bearer [A-Za-z0-9+/=]{20,}')
} finally {
  Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
  Start-Sleep -Milliseconds 500
  Remove-Item $data -Recurse -Force -ErrorAction SilentlyContinue
  if ($fails) { "RESULT: FAIL ($fails)" } else { 'RESULT: PASS' }
}
