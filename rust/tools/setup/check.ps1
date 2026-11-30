# Сквозная проверка установщика на Rust: собирает настоящий однофайловый дистрибутив
# (EditorHelperSetup.exe + payload с EditorHelper.exe) и гоняет его по всем режимам:
# --self-check, мастер установки (окно проходит экраны само — EH_SETUP_AUTOPILOT),
# --update поверх установки, деинсталлятор из папки uninstall.
#
# Система не затрагивается: папка установки и ярлыки — во временной папке, реестр —
# тестовый ключ HKCU\Software\EditorHelperTests\<случайный> (удаляется в конце).
# Окна открываются без активации на втором мониторе.
#
#   powershell -File tools\setup\check.ps1 [-Release]
param([switch]$Release)
$ErrorActionPreference = 'Stop'
# Запуск окон без активации: путь к скрипту — $env:EH_START_NOACTIVATE или по умолчанию
$StartNoActivate = if ($env:EH_START_NOACTIVATE) { $env:EH_START_NOACTIVATE } else { Join-Path $env:USERPROFILE '.claude-tools\start-noactivate.ps1' }
$rust = Resolve-Path "$PSScriptRoot\..\.."
$profileDir = if ($Release) { 'release' } else { 'debug' }
$setup = "$rust\target\$profileDir\EditorHelperSetup.exe"
$pack = "$rust\target\$profileDir\eh-pack.exe"
$app = "$rust\target\$profileDir\EditorHelper.exe"
foreach ($p in $setup, $pack, $app) { if (-not (Test-Path $p)) { throw "нет сборки: $p" } }

$root = Join-Path $env:TEMP "eh-setup-check-$(Get-Random)"
$snaps = Join-Path $root 'snaps'
New-Item -ItemType Directory -Force $root, $snaps | Out-Null
$target = Join-Path $root 'Editor Helper'
$regKey = "Software\EditorHelperTests\setup-$(Get-Random)"
$fails = 0
function Check($name, $ok) { if ($ok) { "  ok   $name" } else { "  FAIL $name"; $script:fails++ } }

Add-Type -Name W -Namespace SetupCheck -ErrorAction SilentlyContinue -MemberDefinition @'
public delegate bool EnumProc(System.IntPtr h, System.IntPtr l);
[DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, System.IntPtr l);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(System.IntPtr h, out uint pid);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowTextW(System.IntPtr h, System.Text.StringBuilder s, int n);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(System.IntPtr h);
[DllImport("user32.dll")] public static extern bool GetWindowRect(System.IntPtr h, out RECT r);
public struct RECT { public int Left, Top, Right, Bottom; }
public static RECT? Find(uint pid, string prefix) {
  RECT? found = null;
  EnumWindows((h, l) => {
    uint p; GetWindowThreadProcessId(h, out p);
    var s = new System.Text.StringBuilder(256); GetWindowTextW(h, s, 256);
    if (p == pid && IsWindowVisible(h) && s.ToString().StartsWith(prefix)) { RECT r; GetWindowRect(h, out r); found = r; return false; }
    return true;
  }, System.IntPtr.Zero);
  return found;
}
'@

# Запуск установщика: без активации, на втором мониторе, с тестовыми переопределениями.
# Возвращает код выхода (из журнала установщика) и положение окна.
function Run-Setup($exe, $arguments, $autopilot) {
  $env:EH_NO_ACTIVATE = '1'
  $env:EH_WINDOW_POS = "$(-1920 + 200),$(339 + 120)"
  $env:EH_SETUP_REGISTRY_KEY = $regKey
  $env:EH_SETUP_DESKTOP_DIR = Join-Path $root 'Desktop'
  $env:EH_SETUP_PROGRAMS_DIR = Join-Path $root 'Programs'
  $env:EH_SETUP_FOLDER = $target
  if ($autopilot) { $env:EH_SETUP_AUTOPILOT = $snaps } else { Remove-Item Env:EH_SETUP_AUTOPILOT -ErrorAction SilentlyContinue }
  $id = & $StartNoActivate -Path $exe -Arguments $arguments
  $p = Get-Process -Id $id
  $rect = $null
  for ($i = 0; $i -lt 50 -and -not $rect -and -not $p.HasExited; $i++) { Start-Sleep -Milliseconds 200; $rect = [SetupCheck.W]::Find([uint32]$id, 'Editor Helper') }
  if ($rect -and $rect.Value.Right -gt 0) { Stop-Process -Id $id -Force; throw "окно установщика не на втором мониторе ($($rect.Value.Left),$($rect.Value.Top))" }
  if (-not $p.WaitForExit(120000)) { Stop-Process -Id $id -Force; throw "$exe $arguments не завершился за 2 минуты" }
  $log = Get-Content "$env:TEMP\EditorHelper-Setup.log" -Tail 30 | Where-Object { $_ -match "\[$id\] exit (\d+)" } | Select-Object -Last 1
  $code = if ($log -match 'exit (\d+)$') { [int]$Matches[1] } else { -1 }
  [pscustomobject]@{ Code = $code; Window = $rect }
}

try {
  "== сборка дистрибутива"
  $payloadDir = Join-Path $root 'payload'
  New-Item -ItemType Directory -Force $payloadDir | Out-Null
  Copy-Item $app "$payloadDir\EditorHelper.exe"
  & $pack pack $payloadDir "$root\payload.ehp" | Out-Host
  & $pack attach $setup "$root\payload.ehp" "$root\EditorHelper-Setup.exe" | Out-Host
  $dist = "$root\EditorHelper-Setup.exe"

  "== --self-check"
  $p = Start-Process $dist -ArgumentList '--self-check' -PassThru -Wait -WindowStyle Hidden
  Check 'целый дистрибутив проходит проверку (код 0)' ($p.ExitCode -eq 0)
  $bytes = [IO.File]::ReadAllBytes($dist); $tail = $bytes.Length - 56; $off = [BitConverter]::ToInt64($bytes, $tail); $len = [BitConverter]::ToInt64($bytes, $tail + 8); $mid = [int]($off + $len / 2); $bytes[$mid] = $bytes[$mid] -bxor 0xFF  # байт посреди payload
  [IO.File]::WriteAllBytes("$root\broken.exe", $bytes)
  $p = Start-Process "$root\broken.exe" -ArgumentList '--self-check' -PassThru -Wait -WindowStyle Hidden
  Check 'испорченный дистрибутив отклонён (код 3)' ($p.ExitCode -eq 3)

  "== мастер установки (окно проходит экраны само)"
  $r = Run-Setup $dist '' $true
  Check "установщик завершился успешно (код $($r.Code))" ($r.Code -eq 0)
  Check 'окно было на втором мониторе' ($r.Window -and $r.Window.Value.Right -le 0)
  $hashSrc = (Get-FileHash $app).Hash
  Check 'EditorHelper.exe установлен и совпадает с исходным' ((Test-Path "$target\EditorHelper.exe") -and (Get-FileHash "$target\EditorHelper.exe").Hash -eq $hashSrc)
  Check 'деинсталлятор = установщик без payload' ((Test-Path "$target\uninstall\EditorHelperSetup.exe") -and (Get-FileHash "$target\uninstall\EditorHelperSetup.exe").Hash -eq (Get-FileHash $setup).Hash)
  $manifest = Get-Content "$target\uninstall\install-manifest.json" -Raw | ConvertFrom-Json
  Check "манифест: версия $($manifest.Version), файлов $($manifest.Files.Count)" ($manifest.Files.Count -eq 2)
  $reg = Get-ItemProperty "HKCU:\$regKey" -ErrorAction SilentlyContinue
  Check "запись в реестре: $($reg.DisplayName)" ($reg -and $reg.InstallLocation -eq $target -and $reg.UninstallString -like '*uninstall\EditorHelperSetup.exe" --uninstall')
  $shell = New-Object -ComObject WScript.Shell
  Check 'ярлык на рабочем столе ведёт в приложение' ($shell.CreateShortcut("$root\Desktop\Editor Helper.lnk").TargetPath -eq "$target\EditorHelper.exe")
  Check 'ярлык удаления в меню «Пуск»' ($shell.CreateShortcut("$root\Programs\Editor Helper\Удалить Editor Helper.lnk").Arguments -eq '--uninstall')
  Check 'служебных папок не осталось' (-not (Test-Path "$target\.eh-staging") -and -not (Test-Path "$target\.eh-rollback") -and -not (Test-Path "$target\.eh-journal.json"))

  "== --update поверх установки (новый payload)"
  Set-Content "$target\мои-заметки.txt" 'не трогать' -Encoding utf8
  "readme v2" | Out-File -Encoding ascii "$payloadDir\readme.txt"
  & $pack pack $payloadDir "$root\payload2.ehp" | Out-Null
  & $pack attach $setup "$root\payload2.ehp" "$root\EditorHelper-Setup-2.exe" | Out-Null
  $r = Run-Setup "$root\EditorHelper-Setup-2.exe" ('--update --no-launch --install-dir "{0}"' -f $target) $true
  Check "обновление завершилось успешно (код $($r.Code))" ($r.Code -eq 0)
  Check 'новый файл версии на месте' (Test-Path "$target\readme.txt")
  Check 'свой файл пользователя не тронут' ((Get-Content "$target\мои-заметки.txt" -Encoding utf8) -eq 'не трогать')
  Check 'ярлыки сохранены' (Test-Path "$root\Desktop\Editor Helper.lnk")

  "== деинсталлятор из папки uninstall"
  Copy-Item "$target\uninstall\EditorHelperSetup.exe" "$root\uninstaller-copy.exe"
  $r = Run-Setup "$target\uninstall\EditorHelperSetup.exe" '--uninstall' $true
  Check "удаление завершилось (код $($r.Code))" ($r.Code -eq 0)
  Check 'файлы приложения удалены' (-not (Test-Path "$target\EditorHelper.exe") -and -not (Test-Path "$target\readme.txt"))
  Check 'чужой файл остался' (Test-Path "$target\мои-заметки.txt")
  Check 'запись в реестре удалена' (-not (Test-Path "HKCU:\$regKey"))
  Check 'ярлыки удалены' (-not (Test-Path "$root\Desktop\Editor Helper.lnk") -and -not (Test-Path "$root\Programs\Editor Helper"))
  Start-Sleep -Seconds 5
  Check 'папка uninstall удалена отложенно' (-not (Test-Path "$target\uninstall"))

  "== снимки окна: $snaps"
  Get-ChildItem $snaps -Filter *.png | ForEach-Object { "  $($_.Name)" }
} finally {
  foreach ($k in 'EH_NO_ACTIVATE', 'EH_WINDOW_POS', 'EH_SETUP_REGISTRY_KEY', 'EH_SETUP_DESKTOP_DIR', 'EH_SETUP_PROGRAMS_DIR', 'EH_SETUP_FOLDER', 'EH_SETUP_AUTOPILOT') { Remove-Item "Env:$k" -ErrorAction SilentlyContinue }
  Remove-Item "HKCU:\$regKey" -Recurse -ErrorAction SilentlyContinue
  Get-ChildItem $root -Exclude snaps -ErrorAction SilentlyContinue | Remove-Item -Recurse -Force -ErrorAction SilentlyContinue
}
"итог: $(if ($fails) { "ошибок $fails" } else { 'всё верно' })"
