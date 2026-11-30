# Сравнение C#- и Rust-версий на этой машине (release-сборки, одинаковые данные).
#   powershell -File tools\bench\bench.ps1 [-Seconds 5] [-Concurrency 16]
#
# Сервер: запуск до первого ответа /health, частная память в покое и после нагрузки,
#   пропускная способность и задержки /api/v1/catalog, /api/v1/resources, /health.
# Клиент: время до главного окна и частная память через 10 с. Оба клиента — на
#   изолированной папке данных и локальном Rust-сервере с демо-каталогом. Окна
#   запускаются свёрнутыми и без активации; если окно всё же видно на основном мониторе,
#   процесс сразу закрывается, замер отбрасывается.
# Установщик: размер дистрибутива.
param([int]$Seconds = 5, [int]$Concurrency = 16, [int]$Runs = 3)
$ErrorActionPreference = 'Stop'
# Запуск окон без активации: путь к скрипту — $env:EH_START_NOACTIVATE или по умолчанию
$StartNoActivate = if ($env:EH_START_NOACTIVATE) { $env:EH_START_NOACTIVATE } else { Join-Path $env:USERPROFILE '.claude-tools\start-noactivate.ps1' }
$rust = (Resolve-Path "$PSScriptRoot\..\..").Path
$repo = Split-Path $rust
$bench = "$rust\target\release\examples\http_bench.exe"
$rsServer = "$rust\target\release\editor-helper-server.exe"
$csServer = "$repo\Editor Helper Server\EditorHelper.Server\bin\Release\net8.0\EditorHelper.Server.exe"
$rsClient = "$rust\target\release\EditorHelper.exe"
$csClientDir = "$repo\Editor Helper Client\Release\publish"
foreach ($p in $bench, $rsServer, $csServer, $rsClient, "$csClientDir\EditorHelper.exe") { if (-not (Test-Path $p)) { throw "нет $p" } }

$work = Join-Path $env:TEMP "eh-bench-$(Get-Random)"
New-Item -ItemType Directory -Force $work | Out-Null
$out = [ordered]@{}

Add-Type -Name B -Namespace Bench -ErrorAction SilentlyContinue -MemberDefinition @'
public delegate bool EnumProc(System.IntPtr h, System.IntPtr l);
[DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, System.IntPtr l);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(System.IntPtr h, out uint pid);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowTextW(System.IntPtr h, System.Text.StringBuilder s, int n);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(System.IntPtr h);
[DllImport("user32.dll")] public static extern bool IsIconic(System.IntPtr h);
[DllImport("user32.dll")] public static extern bool GetWindowRect(System.IntPtr h, out RECT r);
public struct RECT { public int Left, Top, Right, Bottom; }
public static System.IntPtr Find(uint pid, string title) {
  System.IntPtr found = System.IntPtr.Zero;
  EnumWindows((h, l) => {
    uint p; GetWindowThreadProcessId(h, out p);
    var s = new System.Text.StringBuilder(256); GetWindowTextW(h, s, 256);
    if (p == pid && IsWindowVisible(h) && s.ToString() == title) { found = h; return false; }
    return true;
  }, System.IntPtr.Zero);
  return found;
}
'@

function Start-Srv($exe, $data, $port) {
  Copy-Item "$rust\tools\demo\catalog.json" "$data\catalog.json"
  $env:EDITORHELPER_DATA_DIR = $data; $env:EDITORHELPER_PORT = "$port"; $env:EDITORHELPER_LISTEN = '127.0.0.1'
  $env:ASPNETCORE_ENVIRONMENT = 'Development'; $env:EDITORHELPER_RATE_LIMITING = 'false'; $env:EDITORHELPER_PUBLIC_URL = "http://127.0.0.1:$port"
  $env:TELEGRAM_BOT_TOKEN = ''; $env:RUST_LOG = 'warn'; $env:Logging__LogLevel__Default = 'Warning'
  $sw = [Diagnostics.Stopwatch]::StartNew()
  $p = Start-Process $exe -WorkingDirectory (Split-Path $exe) -WindowStyle Hidden -PassThru -RedirectStandardOutput "$data\out.log" -RedirectStandardError "$data\err.log"
  while ($sw.Elapsed.TotalSeconds -lt 30) {
    try { if ((Invoke-WebRequest "http://127.0.0.1:$port/api/v1/health" -UseBasicParsing -TimeoutSec 1).StatusCode -eq 200) { break } } catch { Start-Sleep -Milliseconds 20 }
  }
  [pscustomobject]@{ Process = $p; StartMs = [int]$sw.Elapsed.TotalMilliseconds }
}

function Mem($p) { $p.Refresh(); [math]::Round($p.PrivateMemorySize64 / 1MB, 1) }

try {
  # ---------------------------------------------------------------- сервер
  foreach ($kind in 'csharp', 'rust') {
    $exe = if ($kind -eq 'rust') { $rsServer } else { $csServer }
    $starts = @(); $res = $null
    for ($run = 1; $run -le $Runs; $run++) {
      $port = Get-Random -Minimum 20000 -Maximum 40000
      $data = Join-Path $work "srv-$kind-$run"; New-Item -ItemType Directory -Force $data | Out-Null
      $s = Start-Srv $exe $data $port
      $starts += $s.StartMs
      if ($run -eq $Runs) {
        Start-Sleep -Seconds 2
        $idle = Mem $s.Process
        $res = [ordered]@{ start_ms = $starts; idle_private_mb = $idle }
        foreach ($path in '/api/v1/health', '/api/v1/catalog', '/api/v1/resources') {
          $json = & $bench "http://127.0.0.1:$port$path" $Concurrency $Seconds | ConvertFrom-Json
          $res[$path] = $json
        }
        $res.loaded_private_mb = Mem $s.Process
      }
      Stop-Process -Id $s.Process.Id -Force -ErrorAction SilentlyContinue
      Start-Sleep -Milliseconds 300
    }
    $out["server_$kind"] = $res
  }

  # ---------------------------------------------------------------- клиент
  $port = Get-Random -Minimum 20000 -Maximum 40000
  $data = Join-Path $work 'srv-for-clients'; New-Item -ItemType Directory -Force $data | Out-Null
  $srv = Start-Srv $rsServer $data $port
  $csCopy = Join-Path $work 'cs-client'
  Copy-Item $csClientDir $csCopy -Recurse
  foreach ($kind in 'csharp', 'rust') {
    $exe = if ($kind -eq 'rust') { $rsClient } else { "$csCopy\EditorHelper.exe" }
    $samples = @()
    for ($run = 1; $run -le $Runs; $run++) {
      $ud = Join-Path $work "ud-$kind-$run"; New-Item -ItemType Directory -Force $ud | Out-Null
      @{ CatalogSource = 'remote'; ApiBaseUrl = "http://127.0.0.1:$port"; Language = 'ru'; EffectsEnabled = $true; RequireAuthentication = $false } | ConvertTo-Json | Out-File -Encoding utf8 "$ud\settings.json"
      $env:EDITORHELPER_USER_DATA = $ud
      $env:EH_ALLOW_SECOND_INSTANCE = '1'
      $env:EH_WINDOW_POS = "$(-1920 + 60),$(339 + 40)"
      $sw = [Diagnostics.Stopwatch]::StartNew()
      $id = & $StartNoActivate -Path $exe -Minimized
      $p = Get-Process -Id $id
      $h = [IntPtr]::Zero
      while ($h -eq [IntPtr]::Zero -and $sw.Elapsed.TotalSeconds -lt 30 -and -not $p.HasExited) { $h = [Bench.B]::Find([uint32]$id, 'Editor Helper'); if ($h -eq [IntPtr]::Zero) { Start-Sleep -Milliseconds 10 } }
      $windowMs = [int]$sw.Elapsed.TotalMilliseconds
      if ($h -eq [IntPtr]::Zero) { Stop-Process -Id $id -Force -ErrorAction SilentlyContinue; Write-Warning "${kind}: окно не появилось"; continue }
      $r = New-Object Bench.B+RECT; [Bench.B]::GetWindowRect($h, [ref]$r) | Out-Null
      if (-not [Bench.B]::IsIconic($h) -and $r.Right -gt 0) { Stop-Process -Id $id -Force; throw "${kind}: окно на основном мониторе — замер прерван" }
      Start-Sleep -Seconds 10
      $samples += [ordered]@{ window_ms = $windowMs; private_mb = (Mem $p); threads = $p.Threads.Count }
      Stop-Process -Id $id -Force -ErrorAction SilentlyContinue
      Start-Sleep -Milliseconds 500
    }
    $out["client_$kind"] = $samples
  }
  Stop-Process -Id $srv.Process.Id -Force -ErrorAction SilentlyContinue

  # ---------------------------------------------------------------- размеры
  $csDist = Get-Item "$repo\Setup\output\EditorHelper-Setup-0.0.2-beta.exe" -ErrorAction SilentlyContinue
  $rsDist = Get-ChildItem "$rust\dist\EditorHelper-Setup-*.exe" -ErrorAction SilentlyContinue | Select-Object -First 1
  $out.sizes = [ordered]@{
    csharp_client_folder_mb = [math]::Round((Get-ChildItem $csClientDir -Recurse -File | Measure-Object Length -Sum).Sum / 1MB, 1)
    rust_client_exe_mb = [math]::Round((Get-Item $rsClient).Length / 1MB, 1)
    csharp_server_folder_mb = [math]::Round((Get-ChildItem (Split-Path $csServer) -File | Measure-Object Length -Sum).Sum / 1MB, 1)
    rust_server_exe_mb = [math]::Round((Get-Item $rsServer).Length / 1MB, 1)
    csharp_dist_mb = if ($csDist) { [math]::Round($csDist.Length / 1MB, 1) } else { $null }
    rust_dist_mb = if ($rsDist) { [math]::Round($rsDist.Length / 1MB, 1) } else { $null }
  }
} finally {
  foreach ($k in 'EDITORHELPER_DATA_DIR', 'EDITORHELPER_PORT', 'EDITORHELPER_LISTEN', 'ASPNETCORE_ENVIRONMENT', 'EDITORHELPER_RATE_LIMITING', 'EDITORHELPER_PUBLIC_URL', 'TELEGRAM_BOT_TOKEN', 'RUST_LOG', 'Logging__LogLevel__Default', 'EDITORHELPER_USER_DATA', 'EH_ALLOW_SECOND_INSTANCE', 'EH_WINDOW_POS') { Remove-Item "Env:$k" -ErrorAction SilentlyContinue }
  Get-Process EditorHelper, editor-helper-server, EditorHelper.Server -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$work*" -or $_.Path -eq $rsClient -or $_.Path -eq $rsServer -or $_.Path -eq $csServer } | Stop-Process -Force -ErrorAction SilentlyContinue
  Start-Sleep -Milliseconds 500
  Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
}
$out | ConvertTo-Json -Depth 6
