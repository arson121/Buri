@echo off
setlocal EnableExtensions
title Buri Launcher

set "BURI_DIR=%~dp0"
if "%BURI_DIR:~-1%"=="\" set "BURI_DIR=%BURI_DIR:~0,-1%"

if not exist "%BURI_DIR%\vodka-launcher.exe" (
    echo [ERROR] vodka-launcher.exe was not found in:
    echo         "%BURI_DIR%"
    echo Make sure you extracted the entire Buri ZIP into one folder before running this script.
    pause
    exit /b 1
)

if not exist "%BURI_DIR%\D3D12\D3D12Core.dll" (
    echo ============================================================================
    echo  Buri - First-Time Runtime Check
    echo ============================================================================
    echo.
    echo  Direct3D 12 Agility SDK ^(D3D12\D3D12Core.dll^) is not installed yet.
    echo  You can download it automatically now using Setup-Runtimes-Buri.bat,
    echo  or install it from inside the launcher under System -^> Runtimes.
    echo.
    choice /C YN /N /M "Run Setup-Runtimes-Buri.bat now? [Y/N]: "
    if errorlevel 2 goto :launch
    if exist "%BURI_DIR%\Setup-Runtimes-Buri.bat" (
        call "%BURI_DIR%\Setup-Runtimes-Buri.bat" --no-pause
    )
)

:launch
rem Clear stale per-session tuning overrides so Buri defaults apply cleanly.
set "LARP_CARD_TIMES="
set "LARP_SHADER_REPLACE="
set "LARP_NEAR_THIN_OVER_BUDGET="
set "LARP_NV_RESIDENCY_PRIORITY="
set "LARP_NV_PSO_LEAN=1"
set "LARP_MIP_BIAS=auto-soft"
if exist "%BURI_DIR%\shader-profiles.txt" (
    set "LARP_SHADER_PROFILES=@%BURI_DIR%\shader-profiles.txt"
)

start "" /D "%BURI_DIR%" "%BURI_DIR%\vodka-launcher.exe"
endlocal
