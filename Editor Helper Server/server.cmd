@echo off
setlocal
chcp 65001 >nul

rem Editor Helper server console: start / stop / status / restart / log
rem Usage: server.cmd [start^|stop^|status^|restart^|log]

cd /d "%~dp0"

set "PROJ=EditorHelper.Server\EditorHelper.Server.csproj"
set "EXE=EditorHelper.Server\bin\Debug\net8.0\EditorHelper.Server.exe"
set "LOG=EditorHelper.Server\server-data\server.log"
set "URL=http://127.0.0.1:5080/api/v1/health"

rem Режим запуска: Development с dev-входом, как в run-local.ps1
set "ASPNETCORE_ENVIRONMENT=Development"
set "EDITORHELPER_ENABLE_DEV_LOGIN=true"
set "EDITORHELPER_ALLOW_LEGACY_ADMIN_TOKEN=true"
set "EDITORHELPER_DATA_DIR=%~dp0EditorHelper.Server\server-data"
rem Telegram ID владельца задаётся в окружении (set EDITORHELPER_OWNER_TELEGRAM_ID=...), в файле его нет

if "%~1"=="" goto :start
if /i "%~1"=="start"   goto :start
if /i "%~1"=="stop"    goto :stop
if /i "%~1"=="status"  goto :status
if /i "%~1"=="restart" goto :restart
if /i "%~1"=="log"     goto :log
echo Usage: server.cmd [start^|stop^|status^|restart^|log]
exit /b 0

:start
curl -s --max-time 3 -o nul %URL%
if not errorlevel 1 (
    echo Server is already running: http://127.0.0.1:5080  ^(admin: /admin^)
    echo Use "server.cmd stop" first or "server.cmd restart".
    exit /b 0
)
echo Building server...
dotnet build EditorHelper.Server.sln -v q --nologo
if errorlevel 1 (
    echo.
    echo  BUILD FAILED - see messages above
    pause
    exit /b 1
)
echo Starting server. Admin panel: http://127.0.0.1:5080/admin
echo Press Ctrl+C to stop. All output goes to this window and to the log.
echo.
rem Запуск в отдельном свёрнутом окне с логом в файл, а здесь — живой поток лога
start "Editor Helper Server" /min cmd /c ""%~dp0EditorHelper.Server\bin\Debug\net8.0\EditorHelper.Server.exe" >> "%LOG%" 2>&1"
rem ждём, пока поднимется
set /a tries=0
:waitloop
ping -n 2 127.0.0.1 >nul
curl -s --max-time 2 -o nul %URL%
if not errorlevel 1 goto :up
set /a tries+=1
if %tries% lss 15 goto :waitloop
echo Server did not respond at %URL% within 15s. Check the log:
echo   type "%LOG%"
exit /b 1
:up
echo Server is up: http://127.0.0.1:5080  ^(admin: /admin^)
echo Following the log - press Ctrl+C to stop following ^(the server keeps running^).
echo.
rem Живой поток лога в этой же консоли, начиная с текущего размера файла
for %%s in ("%LOG%") do set "SKIPLINES=0"
powershell -NoProfile -Command "Get-Content -LiteralPath '%LOG%' -Tail 20 -Wait -Encoding UTF8"
exit /b 0

:stop
set "FOUND="
for /f "tokens=2" %%p in ('tasklist /fi "imagename eq EditorHelper.Server.exe" 2^>nul ^| findstr /i "EditorHelper.Server.exe"') do (
    set "FOUND=1"
    echo Stopping PID %%p ...
    taskkill /pid %%p /f >nul 2>&1
)
rem мягкая остановка тоже пробуем: контролировать C у окна не выйдет
if not defined FOUND (
    echo Server is not running.
    exit /b 0
)
ping -n 3 127.0.0.1 >nul
curl -s --max-time 2 -o nul %URL%
if not errorlevel 1 (
    echo Port 5080 still answers - something else may hold it.
    exit /b 1
)
echo Server stopped.
exit /b 0

:status
tasklist /fi "imagename eq EditorHelper.Server.exe" 2>nul | findstr /i "EditorHelper.Server.exe" >nul
if errorlevel 1 (
    echo Process: not running.
) else (
    echo Process: running.
)
curl -s --max-time 3 -o nul %URL%
if errorlevel 1 (
    echo Health  : no response at %URL%
) else (
    echo Health  : OK - http://127.0.0.1:5080  ^(admin: /admin^)
)
exit /b 0

:restart
call "%~f0" stop
call "%~f0" start
exit /b 0

:log
if not exist "%LOG%" (
    echo Log file not found yet: "%LOG%"
    exit /b 0
)
powershell -NoProfile -Command "Get-Content -LiteralPath '%LOG%' -Tail 40 -Wait -Encoding UTF8"
exit /b 0
