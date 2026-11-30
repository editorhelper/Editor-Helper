# Защита рабочего процесса: разработка, сборка и проверки идут только в исходном проекте.
# Установленный Editor Helper (%LOCALAPPDATA%\Programs\Editor Helper или папка из реестра)
# и профиль пользователя (%LOCALAPPDATA%\EditorHelper) — результат установки, а не рабочий
# каталог: в них нельзя собирать, класть артефакты и править файлы.
#
#   . "$PSScriptRoot\tools\dev-guard.ps1"; Assert-EhSourceTree $PSScriptRoot
#   Assert-EhNotInstalledPath $OutputDir 'Папка дистрибутива'

function Get-EhProtectedDirs {
  $dirs = @()
  if ($env:LOCALAPPDATA) {
    $dirs += Join-Path $env:LOCALAPPDATA 'Programs\Editor Helper'
    $dirs += Join-Path $env:LOCALAPPDATA 'EditorHelper'
  }
  foreach ($key in @('HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\EditorHelper',
                     'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\EditorHelper')) {
    try {
      $location = (Get-ItemProperty -LiteralPath $key -ErrorAction Stop).InstallLocation
      if ($location) { $dirs += $location }
    } catch {}
  }
  $dirs | Where-Object { $_ } | ForEach-Object { [IO.Path]::GetFullPath($_).TrimEnd('\') } | Select-Object -Unique
}

function Test-EhInside([string]$Path, [string]$Dir) {
  $full = [IO.Path]::GetFullPath($Path).TrimEnd('\')
  $full.Equals($Dir, [StringComparison]::OrdinalIgnoreCase) -or $full.StartsWith($Dir + '\', [StringComparison]::OrdinalIgnoreCase)
}

function Assert-EhNotInstalledPath([string]$Path, [string]$What = 'Путь') {
  if (-not $Path) { return }
  foreach ($dir in Get-EhProtectedDirs) {
    if (Test-EhInside $Path $dir) {
      throw "$What указывает в установленный Editor Helper или профиль пользователя ($dir). Работайте в исходном проекте, артефакты кладите в отдельную временную папку."
    }
  }
}

function Assert-EhSourceTree([string]$RustRoot) {
  Assert-EhNotInstalledPath $RustRoot 'Каталог сборки'
  if (-not (Test-Path -LiteralPath (Join-Path $RustRoot 'Cargo.toml'))) {
    throw "В $RustRoot нет Cargo.toml: это не исходный проект Editor Helper."
  }
  # Исходный проект — git-репозиторий (основное дерево или git worktree): у установленной
  # программы и распакованных копий его нет
  $git = Get-Command git -ErrorAction SilentlyContinue
  if ($git) {
    $top = & git -C $RustRoot rev-parse --show-toplevel 2>$null
    if ($LASTEXITCODE -ne 0 -or -not $top) {
      throw "$RustRoot не внутри git-репозитория Editor Helper: сборка разрешена только из исходного проекта."
    }
  }
}
