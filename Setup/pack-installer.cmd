@echo off
REM Builds the custom Editor Helper installer.
REM
REM The installer lives in its own folder (Setup) separate from the client:
REM   1. dotnet publish EditorHelper.Setup as ONE self-contained exe (runs without .NET)
REM   2. pack the app payload into payload.lzma via PackTool (fast .NET packer)
REM   3. append payload.lzma to the setup exe (no temp extraction at launch:
REM      the window shows up right away) and self-check the result
REM
REM The app payload comes from the client build folder
REM (..\Editor Helper Client\Release\payload) - the installer never builds the
REM client itself. Run the client's Release\publish.cmd first.
REM
REM Result: Setup\output\EditorHelper-Setup-<version>.exe
REM
REM Comments are in English: Russian text breaks in the Windows console codepage.
setlocal EnableExtensions

REM ROOT = project root (this script sits in <root>\Setup)
for %%I in ("%~dp0..") do set "ROOT=%%~fI"

set "SETUP_DIR=%~dp0EditorHelper.Setup"
set "PAYLOAD=%ROOT%\Editor Helper Client\Release\payload"
set "SETUP_PUBLISH=%~dp0build"
set "OUTPUT=%~dp0output"

echo.
echo  Editor Helper - custom installer build
echo  Client payload: %PAYLOAD%
echo.

if not exist "%PAYLOAD%\EditorHelper.exe" (
    echo  Client payload is missing: %PAYLOAD%
    echo  Run "Editor Helper Client\Release\publish.cmd" first.
    goto :failed
)

echo  [1/4] Cleaning...
if exist "%SETUP_PUBLISH%" rmdir /s /q "%SETUP_PUBLISH%"
if not exist "%OUTPUT%" mkdir "%OUTPUT%"

echo  [2/4] Publishing setup (self-contained single file)...
REM PublishDir: variable without a trailing quote-slash, otherwise cmd glues
REM the value with the rest of the arguments
set "PUBDIR=%~dp0build"
dotnet publish "%SETUP_DIR%\EditorHelper.Setup.csproj" -c Release -r win-x64 --self-contained true -p:PublishDir="%PUBDIR%" -p:PublishSingleFile=true -p:IncludeNativeLibrariesForSelfExtract=true -p:EnableCompressionInSingleFile=true -p:DebugType=none --nologo
if errorlevel 1 goto :failed

if not exist "%SETUP_PUBLISH%\EditorHelperSetup.exe" goto :failed

echo  [3/4] Packing payload...
dotnet build "%SETUP_DIR%\PackTool.csproj" -c Release --nologo -v quiet
if errorlevel 1 goto :failed
"%SETUP_DIR%\bin\Release\net8.0\PackTool.exe" "%PAYLOAD%" "%SETUP_PUBLISH%\payload.lzma"
if errorlevel 1 goto :failed

if not exist "%SETUP_PUBLISH%\payload.lzma" goto :failed

REM Build gate (item 7): payload.lzma must be larger than 1 MB. An installer
REM without a payload would produce a dist that fails at install time with
REM "app files not found" - such a build must not go out.
for %%F in ("%SETUP_PUBLISH%\payload.lzma") do set "PAYLOAD_SIZE=%%~zF"
if %PAYLOAD_SIZE% LSS 1048576 (
    echo  payload.lzma is only %PAYLOAD_SIZE% bytes - the app files did not
    echo  reach the packer. Check the client Release\publish.cmd output.
    goto :failed
)

echo  [4/4] Finalizing single-file installer...
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0make-setup-dist.ps1" -SetupDir "%SETUP_PUBLISH%" -OutputDir "%OUTPUT%"
if errorlevel 1 goto :failed

echo.
echo  Done. Installer directory: %OUTPUT%
echo.
endlocal
exit /b 0

:failed
echo.
echo  INSTALLER BUILD FAILED
echo.
endlocal
exit /b 1
