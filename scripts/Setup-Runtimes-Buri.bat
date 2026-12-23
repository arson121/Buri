@echo off
setlocal EnableExtensions
title Buri - Runtime Downloader & Quick Setup

set "BURI_DIR=%~dp0"
if "%BURI_DIR:~-1%"=="\" set "BURI_DIR=%BURI_DIR:~0,-1%"
set "NO_PAUSE=0"
if /I "%~1"=="--no-pause" set "NO_PAUSE=1"

if not exist "%BURI_DIR%\scripts\get-runtimes.ps1" (
    echo [ERROR] Missing scripts\get-runtimes.ps1 in "%BURI_DIR%".
    echo Please extract the full Buri release ZIP into one folder.
    pause
    exit /b 1
)

:menu
cls
echo ============================================================================
echo  Buri - Automated Runtime Setup ^(PowerShell Wrapper^)
echo ============================================================================
echo  Folder: %BURI_DIR%
echo.
echo  Downloads SHA-256 verified runtimes using scripts\get-runtimes.ps1
echo  ^(bypasses Windows PowerShell script execution policy automatically^).
echo.
echo   [1] GTX 16-Series / Non-RTX Recommended  ^(D3D12, FSR, XeSS, SDL3^)
echo   [2] NVIDIA RTX Full Pack                 ^(D3D12, DLSS, Streamline, MFG, FSR, XeSS, SDL3^)
echo   [3] AMD Radeon Recommended               ^(D3D12, FSR, XeSS, SDL3^)
echo   [4] Direct3D 12 Core Only                ^(D3D12^)
echo   [5] Launch Buri directly via CLI         ^(no WebView2 needed^)
echo   [0] Exit
echo.
choice /C 123450 /N /M "Select an option [1-5, 0 to exit]: "
set "PICK=%ERRORLEVEL%"

if "%PICK%"=="6" exit /b 0
if "%PICK%"=="5" goto :cli_launch
if "%PICK%"=="4" set "COMPONENTS=D3D12"
if "%PICK%"=="3" set "COMPONENTS=D3D12,FSR,XeSS,SDL3"
if "%PICK%"=="2" set "COMPONENTS=D3D12,DLSS,Streamline,MFG,FSR,XeSS,SDL3"
if "%PICK%"=="1" set "COMPONENTS=D3D12,FSR,XeSS,SDL3"

echo.
echo Downloading verified runtimes: %COMPONENTS%
echo.
pushd "%BURI_DIR%"
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%BURI_DIR%\scripts\get-runtimes.ps1" -Components %COMPONENTS%
set "PS_ERR=%ERRORLEVEL%"
popd

echo.
if "%PS_ERR%"=="0" (
    echo [OK] Runtimes installed successfully in "%BURI_DIR%".
    echo      You can now run Play-Buri.bat to open the Buri launcher!
) else (
    echo [ERROR] Runtime download exited with code %PS_ERR%.
    echo         Check your internet connection and try again.
)
if "%NO_PAUSE%"=="0" pause
exit /b %PS_ERR%

:cli_launch
cls
echo ============================================================================
echo  Buri - Direct Command-Line Launch ^(No WebView2 Required^)
echo ============================================================================
echo.
set "GAME_EXE="
set /p "GAME_EXE=Paste full path to game_scarlett_master.exe (without quotes): "
if "%GAME_EXE%"=="" goto :menu
set "GAME_EXE=%GAME_EXE:"=%"
if not exist "%GAME_EXE%" (
    echo [ERROR] File not found: "%GAME_EXE%"
    pause
    goto :menu
)

set "RES=1920x1080"
set /p "RES=Output resolution [default 1920x1080]: "
if "%RES%"=="" set "RES=1920x1080"

set "FPS=60"
set /p "FPS=Frame rate cap [default 60]: "
if "%FPS%"=="" set "FPS=60"

set "PROFILE=series-s"
set /p "PROFILE=Console profile (series-s or series-x) [default series-s]: "
if "%PROFILE%"=="" set "PROFILE=series-s"

echo.
echo Launching Buri (%PROFILE%, %RES% @ %FPS% FPS)...
pushd "%BURI_DIR%"
set "LARP_CARD_TIMES="
set "LARP_SHADER_REPLACE="
set "LARP_NEAR_THIN_OVER_BUDGET="
if exist "%BURI_DIR%\shader-profiles.txt" set "LARP_SHADER_PROFILES=@%BURI_DIR%\shader-profiles.txt"
if exist "%BURI_DIR%\fsr" set "LARP_FSR_PATH=%BURI_DIR%\fsr"
if exist "%BURI_DIR%\xess" set "LARP_XESS_PATH=%BURI_DIR%\xess"
if exist "%BURI_DIR%\dlss" set "LARP_DLSS_PATH=%BURI_DIR%\dlss"
if exist "%BURI_DIR%\streamline" set "LARP_STREAMLINE_DIR=%BURI_DIR%\streamline"
if exist "%BURI_DIR%\mfg\MFGUnlocker.dll" set "LARP_MFG_UNLOCKER=%BURI_DIR%\mfg\MFGUnlocker.dll"
set "LARP_RESOLUTION=%RES%"
set "LARP_FRAME_RATE=%FPS%"

"%BURI_DIR%\vodka.exe" run "%GAME_EXE%" --execute --console %PROFILE%
set "RUN_ERR=%ERRORLEVEL%"
popd
echo.
echo Buri exited with code %RUN_ERR%.
pause
exit /b %RUN_ERR%
