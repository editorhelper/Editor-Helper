@echo off
REM Builds the release payload: self-contained publish, ready to be packaged
REM by the installer. No obfuscation - the client ships readable IL because the
REM project is open source, and the client holds no secrets to protect.
REM
REM The app is offline-first: the bundled Data catalog ships with the payload
REM so the app works fully without a server. The optional server URL (login,
REM favorites, updates) is still baked in via the first argument.
REM
REM Output goes to Release\payload, which the installer in ..\..\Setup
REM packages (see Setup\pack-installer.cmd).
REM
REM   publish.cmd                       -- local server address as default
REM   publish.cmd https://api.example.com
REM
REM Comments are in English: Russian text breaks in the Windows console codepage.
setlocal EnableExtensions

cd /d "%~dp0.."

set "API_URL=%~1"
if "%API_URL%"=="" set "API_URL=http://127.0.0.1:5080"

set "PAYLOAD=Release\payload"
set "PUBLISH=Release\publish"

echo.
echo  Editor Helper - release build
echo  API address (optional online features): %API_URL%
echo.

echo  [1/4] Cleaning previous output...
if exist "%PAYLOAD%" rmdir /s /q "%PAYLOAD%"
if exist "%PUBLISH%" rmdir /s /q "%PUBLISH%"

echo  [2/4] Publishing self-contained build...
REM Self-contained: a user does not need the .NET runtime installed.
REM The catalog source is always local now: offline-first, the server is
REM an optional enhancement when reachable.
dotnet publish EditorHelper.csproj -c Release -r win-x64 --self-contained true ^
    -p:PublishDir=%PUBLISH%\ -p:EhDefaultApiBaseUrl="%API_URL%" ^
    -p:DebugType=none -p:PublishReadyToRun=false --nologo -v quiet
if errorlevel 1 goto :failed

echo  [3/4] Assembling payload...
xcopy "%PUBLISH%\*" "%PAYLOAD%\" /e /i /q /y >nul
if errorlevel 1 goto :failed

echo  [4/4] Checking payload...
if not exist "%PAYLOAD%\EditorHelper.exe" goto :failed
if not exist "%PAYLOAD%\EditorHelper.dll" goto :failed
REM The offline catalog must be present: without it the app has nothing to
REM show without a server
if not exist "%PAYLOAD%\Data\Catalog\catalog.json" goto :no_catalog
if exist "%PAYLOAD%\settings.json" goto :dev_file
if exist "%PAYLOAD%\EditorHelper.pdb" goto :dev_file

echo.
echo  Done. Payload: %PAYLOAD%
echo  Next: ..\..\Setup\pack-installer.cmd
echo.
endlocal
exit /b 0

:no_catalog
echo.
echo  FAILED: the offline catalog (Data\Catalog\catalog.json) is missing from
echo  the payload. The app is offline-first and needs the bundled catalog.
echo.
endlocal
exit /b 1

:dev_file
echo.
echo  FAILED: a development or debug file reached the payload.
echo.
endlocal
exit /b 1

:failed
echo.
echo  BUILD FAILED - see the messages above
echo.
endlocal
exit /b 1
