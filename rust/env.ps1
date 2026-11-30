# Окружение для сборки Rust-части на Windows: rustup (gnu) + портативный GCC (нужен для C-библиотек)
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:USERPROFILE\.claude-tools\mingw64-gcc\mingw64\bin;" + $env:PATH
# zig — для cargo zigbuild (сервер под Linux)
$env:PATH = "$env:USERPROFILE\.claude-tools\zig;" + $env:PATH
# Только исходный проект: не установленная программа и не профиль пользователя
. (Join-Path $PSScriptRoot 'tools\dev-guard.ps1')
Assert-EhSourceTree $PSScriptRoot
$env:CARGO_TARGET_DIR = Join-Path $PSScriptRoot "target"
# Сборка не должна отнимать всю память и процессор у остальных программ
if (-not $env:CARGO_BUILD_JOBS) { $env:CARGO_BUILD_JOBS = "6" }
