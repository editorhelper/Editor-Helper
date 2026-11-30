# Изолированные замеры; только собственный процесс, реальные настройки не используются.
param([Parameter(Mandatory=$true)][string]$Client,[Parameter(Mandatory=$true)][string]$OutputDir,[int]$Seconds=20,[string]$UiScript='',[string]$Scale='1',[ValidateSet('ru','en')][string]$Language='ru',[string]$CatalogFile='',[string]$SnapshotPages='',[switch]$Activate,[switch]$AssumeActive,[switch]$NoEffects,[switch]$Minimize,[switch]$RendererMetrics,[ValidateRange(0,24)][int]$SeedLogMiB=0)
$ErrorActionPreference = 'Stop'
$Client = (Resolve-Path -LiteralPath $Client).Path
if (Test-Path -LiteralPath $OutputDir) { throw 'Нужна новая папка измерения' }
$root = [IO.Path]::GetFullPath($OutputDir)
New-Item -ItemType Directory -Force -Path "$root\app\Data\Catalog", "$root\profile", "$root\screenshots" | Out-Null
if($SeedLogMiB -gt 0){
  $logRoot=New-Item -ItemType Directory -Path "$root\profile\logs"
  $line=(@{time='2026-11-20T10:00:00.000Z';level='INFO';component='fixture';message=('synthetic history ' * 24);pid=0}|ConvertTo-Json -Compress)+"`n"
  $content=$line * [int][Math]::Ceiling(($SeedLogMiB * 1MB / 12) / [Text.Encoding]::UTF8.GetByteCount($line))
  foreach($sink in @('editor-helper.log','installer.log','updater.log')){
    foreach($suffix in @('','.1','.2','.3')){[IO.File]::WriteAllText((Join-Path $logRoot.FullName "$sink$suffix"),$content,[Text.UTF8Encoding]::new($false))}
  }
}
Copy-Item -LiteralPath $Client -Destination "$root\app\EditorHelper.exe"
[IO.File]::WriteAllText("$root\app\Data\Catalog\catalog.json", '{"resources":[]}')
if($CatalogFile){Copy-Item -LiteralPath $CatalogFile -Destination "$root\app\Data\Catalog\catalog.json"}
[IO.File]::WriteAllText("$root\profile\settings.json", (@{CatalogSource='local';ApiBaseUrl='http://127.0.0.1:1';Language=$Language;EffectsEnabled=(-not $NoEffects)} | ConvertTo-Json -Compress))
$names = @('EDITORHELPER_USER_DATA','EH_ALLOW_SECOND_INSTANCE','EH_NO_ACTIVATE','EH_WINDOW_POS','EH_UI_SCRIPT','EH_SNAPSHOT_DIR','EH_SNAPSHOT_PAGES','EH_SNAPSHOT_DELAY_MS','SLINT_DEBUG_PERFORMANCE','SLINT_SCALE_FACTOR','EH_CAPTURE_LINKS_FILE','EH_LOG_EXPORT_FILE','EH_PERF_ASSUME_ACTIVE','EH_REDUCED_MOTION')
$previous=@{}
foreach ($name in $names) { $previous[$name]=[Environment]::GetEnvironmentVariable($name,'Process') }
$process=$null
try {
  $env:EDITORHELPER_USER_DATA="$root\profile"
  # Настройки эффектов у приложения нет: -NoEffects = системное «уменьшить движение»
  if($NoEffects){$env:EH_REDUCED_MOTION='1'}
  $env:EH_ALLOW_SECOND_INSTANCE='1'
  $env:EH_NO_ACTIVATE='1'
  $env:EH_WINDOW_POS='-1720,200'
  $env:SLINT_SCALE_FACTOR=$Scale
  $env:EH_UI_SCRIPT=$null
  $env:EH_SNAPSHOT_DIR=$null
  $env:EH_SNAPSHOT_PAGES=$null
  $env:EH_CAPTURE_LINKS_FILE="$root\links.txt"
  $env:EH_LOG_EXPORT_FILE="$root\export.log"
  if ($UiScript) { $env:EH_UI_SCRIPT=(Resolve-Path -LiteralPath $UiScript).Path; $env:EH_SNAPSHOT_DIR="$root\screenshots" }
  if ($SnapshotPages) { $env:EH_SNAPSHOT_PAGES=$SnapshotPages;$env:EH_SNAPSHOT_DIR="$root\screenshots";$env:EH_SNAPSHOT_DELAY_MS='6000' }
  # Частоты активного окна без захвата фокуса (на основном мониторе может быть игра)
  $env:EH_PERF_ASSUME_ACTIVE=if($AssumeActive){'1'}else{$null}
  if ($RendererMetrics) { $env:SLINT_DEBUG_PERFORMANCE='refresh_lazy,console' }
  else { $env:SLINT_DEBUG_PERFORMANCE=$null }
  if(-not ('EhProfileWindow' -as [type])){
    Add-Type -TypeDefinition @"
using System;using System.Text;using System.Runtime.InteropServices;
public class EhProfileWindow {
 public delegate bool EnumProc(IntPtr h,IntPtr l);
 [DllImport("user32.dll")]public static extern bool EnumWindows(EnumProc f,IntPtr l);
 [DllImport("user32.dll")]public static extern uint GetWindowThreadProcessId(IntPtr h,out uint p);
 [DllImport("user32.dll",CharSet=CharSet.Unicode)]public static extern int GetWindowTextW(IntPtr h,StringBuilder s,int n);
 [DllImport("user32.dll")]public static extern bool IsWindowVisible(IntPtr h);
 [DllImport("user32.dll")]public static extern bool SetForegroundWindow(IntPtr h);
 [DllImport("user32.dll")]public static extern bool ShowWindow(IntPtr h,int n);
 [DllImport("user32.dll")]public static extern IntPtr GetForegroundWindow();
 public static IntPtr Find(uint pid){IntPtr found=IntPtr.Zero;EnumWindows((h,l)=>{uint p;GetWindowThreadProcessId(h,out p);var s=new StringBuilder(256);GetWindowTextW(h,s,256);if(p==pid&&IsWindowVisible(h)&&s.ToString()=="Editor Helper"){found=h;return false;}return true;},IntPtr.Zero);return found;}
}
"@
  }
  $watch=[Diagnostics.Stopwatch]::StartNew()
  $process=Start-Process -FilePath "$root\app\EditorHelper.exe" -WorkingDirectory "$root\app" -WindowStyle Hidden -PassThru -RedirectStandardError "$root\renderer.stderr"
  $null=$process.Handle
  $firstWindow=$null
  # Не ждать первого медленного WMI query перед фиксацией готового окна.
  while ($watch.Elapsed.TotalSeconds -lt 15 -and -not $process.HasExited) {
    $process.Refresh()
    if ([EhProfileWindow]::Find([uint32]$process.Id) -ne [IntPtr]::Zero) { $firstWindow=$watch.Elapsed.TotalMilliseconds; break }
    Start-Sleep -Milliseconds 50
  }
  # Свёрнутое окно (SW_SHOWMINNOACTIVE: без активации) — замер фоновой нагрузки
  if($Minimize){
    $minHwnd=[EhProfileWindow]::Find([uint32]$process.Id)
    if($minHwnd -eq [IntPtr]::Zero){throw 'Окно для сворачивания не найдено'}
    Start-Sleep -Milliseconds 1500
    [EhProfileWindow]::ShowWindow($minHwnd,7)|Out-Null
  }
  $samples=@()
  $activated=$false
  if($Activate){

    $profileHwnd=[EhProfileWindow]::Find([uint32]$process.Id)
    for($attempt=0;$attempt -lt 60 -and $profileHwnd -eq [IntPtr]::Zero;$attempt++){Start-Sleep -Milliseconds 50;$profileHwnd=[EhProfileWindow]::Find([uint32]$process.Id)}
    [EhProfileWindow]::ShowWindow($profileHwnd,9)|Out-Null
    [EhProfileWindow]::SetForegroundWindow($profileHwnd)|Out-Null
    Start-Sleep -Milliseconds 100
    $activated=[EhProfileWindow]::GetForegroundWindow() -eq $profileHwnd
    if(-not $activated){throw 'Cannot activate isolated test window'}
  }
  $gpuAvailable=$false
  while ($watch.Elapsed.TotalSeconds -lt $Seconds -and -not $process.HasExited) {
    $process.Refresh()
    if ($null -eq $firstWindow -and [EhProfileWindow]::Find([uint32]$process.Id) -ne [IntPtr]::Zero) { $firstWindow=$watch.Elapsed.TotalMilliseconds }
    $gpu=$null
    try {
      $engines=@(Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUEngine -ErrorAction Stop | Where-Object { $_.Name -like ('pid_' + $process.Id + '_*') -and $_.Name -like '*engtype_3D*' })
      if ($engines.Count) { $gpuAvailable=$true; $gpu=($engines | Measure-Object UtilizationPercentage -Sum).Sum }
    } catch { }
    if ($process.HasExited) { break }
    $samples += [pscustomobject]@{ seconds=$watch.Elapsed.TotalSeconds; cpuMilliseconds=$process.TotalProcessorTime.TotalMilliseconds; workingSetBytes=$process.WorkingSet64; privateBytes=$process.PrivateMemorySize64; peakWorkingSetBytes=$process.PeakWorkingSet64; gpu3DPercent=$gpu }
    Start-Sleep -Milliseconds 500
  }
  $steady=@($samples | Where-Object { $_.seconds -ge 5 })
  $cpu=$null
  if ($steady.Count -gt 1) { $cpu=100*($steady[-1].cpuMilliseconds-$steady[0].cpuMilliseconds)/(1000*($steady[-1].seconds-$steady[0].seconds)) }
  $result=[ordered]@{ clientSha256=(Get-FileHash -LiteralPath $Client).Hash; scale=$Scale; effects=(-not $NoEffects); activated=$false; firstWindowMilliseconds=$firstWindow; steadyCpuPercentOfOneCore=$cpu; meanWorkingSetBytes=($steady | Measure-Object workingSetBytes -Average).Average; meanPrivateBytes=($steady | Measure-Object privateBytes -Average).Average; peakWorkingSetBytes=($samples | Measure-Object peakWorkingSetBytes -Maximum).Maximum; gpuCountersAvailable=$gpuAvailable; gpu3DMeanPercent=($steady | Measure-Object gpu3DPercent -Average).Average; adapters=@(Get-CimInstance Win32_VideoController | Select-Object -ExpandProperty Name); samples=$samples }
  $result.activated=$activated
  $result.assumeActive=[bool]$AssumeActive
  $result.minimized=[bool]$Minimize
  if($RendererMetrics){$result.rendererFramesPerSecond=@(Get-Content "$root\renderer.stderr" | ForEach-Object {if($_ -match 'average frames per second: (\d+)'){[int]$matches[1]}})}
  $result.firstWindowMethod='visible exact-title window of child process'
  $stages=@{}
  Get-Content "$root\profile\logs\editor-helper.log" -Tail 150 -ErrorAction SilentlyContinue | ForEach-Object {
    try {$entry=$_|ConvertFrom-Json;if($entry.pid -eq $process.Id -and $entry.component -eq 'startup.stage' -and $entry.message -match '^([a-z_]+): ([0-9.]+) ms$'){$stages[$matches[1]]=[double]::Parse($matches[2],[Globalization.CultureInfo]::InvariantCulture)}}catch{}
  }
  $result.startupStagesMs=$stages
  $result | ConvertTo-Json -Depth 7 | Set-Content -LiteralPath "$root\metrics.json" -Encoding UTF8
  Write-Output ('METRICS: ' + "$root\metrics.json")
} finally {
  # Завершаем только запущенную здесь отдельную копию; рабочий клиент не затрагивается.
  if ($process -and -not $process.HasExited) { Stop-Process -Id $process.Id -Force }
  foreach ($name in $names) { [Environment]::SetEnvironmentVariable($name,$previous[$name],'Process') }
}
