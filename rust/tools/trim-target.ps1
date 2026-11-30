# Чистка кэша сборки (target) от устаревших частей.
#
# Cargo никогда не удаляет старые результаты сам: каждая смена зависимостей, профиля или
# набора фич оставляет в target\<профиль>\build ещё один комплект, плюс копятся каталоги
# инкрементальной сборки. За неделю работы target дорастал до ~30 ГБ.
#
# Как определяется «нужное»: обычные команды сборки проекта гоняются с --message-format=json.
# Для свежих частей cargo ничего не компилирует, но всё равно перечисляет их файлы — по ним
# собирается список живых каталогов, остальные удаляются. Если какая-то команда упала
# (ошибка компиляции посреди работы), ничего не удаляется: список был бы неполным.
#
#   .\tools\trim-target.ps1            # показать, сколько освободится, и удалить
#   .\tools\trim-target.ps1 -DryRun    # только показать
#   .\tools\trim-target.ps1 -Full      # cargo clean целиком (следующая сборка — с нуля, ~10 мин)

#   .\tools\trim-target.ps1 -IfOverGB 12   # только если target больше 12 ГБ (так зовёт make-dist)
#   $env:EH_TRIM_LIST=1; .\tools\trim-target.ps1 -DryRun   # и список того, что удалится

param(
    [switch]$DryRun,
    [switch]$Full,
    [double]$IfOverGB = 0,
    # Релиз собирается с адресом сервера (как в make-dist.ps1): без него проверка пересобрала
    # бы релиз заново и оставила в target\release программу без адреса сервера
    [string]$ApiBaseUrl = "https://80.47.238.32"
)
# Не Stop: в PowerShell 5.1 любой вывод cargo в stderr тогда стал бы ошибкой
$ErrorActionPreference = "Continue"
$rust = Split-Path $PSScriptRoot -Parent
. (Join-Path $rust "env.ps1")
Set-Location $rust
$target = $env:CARGO_TARGET_DIR

function Get-Bytes([string]$path) {
    if (-not (Test-Path -LiteralPath $path)) { return 0 }
    [double](Get-ChildItem -LiteralPath $path -Recurse -Force -File -ErrorAction SilentlyContinue | Measure-Object Length -Sum).Sum
}
function Get-SizeGB([string]$path) { [math]::Round((Get-Bytes $path) / 1GB, 2) }

$before = Get-SizeGB $target
Write-Host "target сейчас: $before ГБ"
if ($IfOverGB -gt 0 -and $before -le $IfOverGB) { return }

if ($Full) {
    if (-not $DryRun) { cargo clean; Write-Host "target очищен полностью" }
    return
}

# Команды, которыми проект реально собирается (README, flows.txt, make-dist.ps1, snap.ps1).
# Части, которые не нужны ни одной из них, считаются устаревшими.
# Адрес сервера входит в отпечаток сборки eh-client, поэтому задаётся ровно как обычно:
# отладка — без него, дистрибутив — с ним (метка RELEASE-URL).
$commands = @(
    @("build", "-p", "eh-app", "--features", "ui-script"),
    @("build", "-p", "eh-server"),
    @("test", "--workspace", "--no-run"),
    @("RELEASE-URL", "build", "--release", "-p", "eh-app", "-p", "eh-setup"),
    @("build", "--release", "-p", "eh-demo-installer")
)
$linux = "x86_64-unknown-linux-gnu"
$haveZig = $null -ne (Get-Command cargo-zigbuild -ErrorAction SilentlyContinue)
if ($haveZig) { $commands += , @("zigbuild", "--release", "-p", "eh-server", "--target", "$linux.2.35") }

$keep = @{}
$uplifted = @()
$savedUrl = $env:EH_DEFAULT_API_BASE_URL
foreach ($c in $commands) {
    if ($c[0] -eq "RELEASE-URL") {
        $c = $c[1..($c.Count - 1)]
        $env:EH_DEFAULT_API_BASE_URL = $ApiBaseUrl
    } else {
        Remove-Item Env:EH_DEFAULT_API_BASE_URL -ErrorAction SilentlyContinue
    }
    Write-Host ("  проверка: cargo " + ($c -join " "))
    $lines = & cargo @c --message-format=json 2>$null
    $code = $LASTEXITCODE
    $env:EH_DEFAULT_API_BASE_URL = $savedUrl
    if ($code -ne 0) {
        Write-Host "Команда не собралась — чистка отменена, ничего не удалено." -ForegroundColor Yellow
        exit 1
    }
    foreach ($l in $lines) {
        if (-not $l.StartsWith("{")) { continue }
        $m = $l | ConvertFrom-Json
        $paths = @()
        if ($m.reason -eq "compiler-artifact") { $paths = @($m.filenames) }
        elseif ($m.reason -eq "build-script-executed") { $paths = @($m.out_dir) }
        foreach ($p in $paths) {
            # ...\target\<профиль>[\<цель>]\build\<пакет>\<хеш>\... -> ключ до хеша включительно
            $n = $p -replace "/", "\"
            $i = $n.IndexOf("\build\")
            if ($i -lt 0) {
                # Программы (bin) cargo называет по копии в корне профиля (target\release\X.exe),
                # а не по их каталогу в build — такой каталог узнаётся по тому же файлу в out\
                if (Test-Path -LiteralPath $n -PathType Leaf) { $uplifted += , (Get-Item -LiteralPath $n) }
                continue
            }
            $rest = $n.Substring($i + 7).Split("\")
            if ($rest.Count -ge 2) { $keep[($n.Substring(0, $i + 7) + $rest[0] + "\" + $rest[1]).ToLowerInvariant()] = $true }
        }
    }
}
Write-Host "Нужных частей: $($keep.Count)"

# Каталоги профилей, которые чистятся. Linux-сборка без zigbuild не трогается: нечем проверить.
$profiles = @("debug", "release") | ForEach-Object { Join-Path $target $_ }
if ($haveZig) { $profiles += Join-Path $target "$linux\release" }

# Программы, которые собирает хотя бы одна команда: «профиль\имя» без .exe
$upliftedNames = @{}
foreach ($u in $uplifted) {
    if ($u.Extension -eq ".exe" -or $u.Extension -eq "") {
        # Примеры копируются в <профиль>\examples
        $dir = $u.DirectoryName
        if ($u.Directory.Name -eq "examples") { $dir = $u.Directory.Parent.FullName }
        $upliftedNames[($dir + "\" + [IO.Path]::GetFileNameWithoutExtension($u.Name)).ToLowerInvariant()] = $true
    }
}
$bins = @{}
$stale = @()
foreach ($prof in $profiles) {
    $build = Join-Path $prof "build"
    if (-not (Test-Path -LiteralPath $build)) { continue }
    foreach ($pkg in Get-ChildItem -LiteralPath $build -Directory) {
        foreach ($unit in Get-ChildItem -LiteralPath $pkg.FullName -Directory) {
            if ($keep.ContainsKey(($unit.FullName + "").ToLowerInvariant())) { continue }
            # Пустые каталоги cargo заводит заново на каждой сборке — удалять их незачем
            $files = @(Get-ChildItem -LiteralPath $unit.FullName -Recurse -File -Force -ErrorAction SilentlyContinue)
            if ($files.Count -eq 0) { continue }
            # Каталог программы. Один и тот же exe бывает нужен в двух вариантах (обычная сборка
            # и сборка для тестов с другим набором фич), а копия в корне — от последнего из них,
            # так что точно не различить: оставляются два свежих варианта каждой программы.
            $bin = Get-ChildItem -LiteralPath (Join-Path $unit.FullName "fingerprint") -File -ErrorAction SilentlyContinue |
                Where-Object { $_.Name -match "^(bin|example)-.+\.json$" } | Select-Object -First 1
            if ($bin) {
                $name = $bin.BaseName -replace "^(bin|example)-", ""
                if ($upliftedNames.ContainsKey(($prof + "\" + $name).ToLowerInvariant())) {
                    $key = ($pkg.FullName + "\" + $name).ToLowerInvariant()
                    if (-not $bins.ContainsKey($key)) { $bins[$key] = @() }
                    $bins[$key] += , [pscustomobject]@{ FullName = $unit.FullName; Time = $bin.LastWriteTimeUtc }
                    continue
                }
            }
            $stale += $unit.FullName
        }
    }
    # Инкрементальная сборка: на каждый вариант крейта свой каталог, старые варианты не
    # удаляются. Оставляются четыре свежих на крейт (библиотека, программа, тесты,
    # сборка с ui-script), потеря остальных стоит одной неинкрементальной пересборки крейта.
    $inc = Join-Path $prof "incremental"
    if (Test-Path -LiteralPath $inc) {
        Get-ChildItem -LiteralPath $inc -Directory |
            Group-Object { $_.Name -replace "-[^-]+$", "" } |
            ForEach-Object { $_.Group | Sort-Object LastWriteTime -Descending | Select-Object -Skip 4 } |
            ForEach-Object { $stale += $_.FullName }
    }
}

foreach ($group in $bins.Values) {
    $group | Sort-Object Time -Descending | Select-Object -Skip 2 | ForEach-Object { $stale += $_.FullName }
}

$freed = 0
foreach ($d in $stale) { $freed += Get-Bytes $d }
Write-Host ("Устаревших каталогов: {0}, это ~{1} ГБ" -f $stale.Count, [math]::Round($freed / 1GB, 1))
if ($DryRun) { if ($env:EH_TRIM_LIST) { $stale | ForEach-Object { $_.Substring($target.Length) } }; return }

foreach ($d in $stale) { Remove-Item -LiteralPath $d -Recurse -Force -ErrorAction SilentlyContinue }
# Пустые каталоги пакетов
foreach ($prof in $profiles) {
    $build = Join-Path $prof "build"
    if (Test-Path -LiteralPath $build) {
        Get-ChildItem -LiteralPath $build -Directory | Where-Object { -not (Get-ChildItem -LiteralPath $_.FullName -Force) } |
            ForEach-Object { Remove-Item -LiteralPath $_.FullName -Force }
    }
}
Write-Host "target после чистки: $(Get-SizeGB $target) ГБ"
