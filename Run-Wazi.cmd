@echo off
setlocal
cd /d "%~dp0"
title Wazi Code - Local build
set "app=%~dp0target\Wazi Code\Wazi Code.exe"
if /i "%~1"=="rebuild" goto build
if not exist "target\Wazi Code\.ready-4.0.0" goto build
for %%F in ("Wazi Code.exe" "Wazi Connect.exe" "opencode-cli.exe" "gh.exe" "Browser\index.json" "Browser\engine.tar.zst") do if not exist "target\Wazi Code\%%~F" goto build
goto run
:build
echo Wazi Code 4.0.0   /   Local Windows x64 build
echo First build downloads dependencies and may take some time.
echo Leave this window open. The app will start when the build succeeds.
for %%P in (git rustup cargo node go powershell) do (
  where %%P >nul 2>&1
  if errorlevel 1 (
    echo Missing %%P. See docs\local-build.md for setup.
    goto failed
  )
)
if exist "target\Wazi Code\.ready-4.0.0" del "target\Wazi Code\.ready-4.0.0"
powershell.exe -NoProfile -File "%~dp0Build-Wazi.ps1" -Optimized
if errorlevel 1 goto failed
if not exist "%app%" goto failed
echo ready>"target\Wazi Code\.ready-4.0.0"
:run
start "" /D "%~dp0target\Wazi Code" "%app%"
if errorlevel 1 goto failed
exit /b 0
:failed
echo Wazi could not start. Review the error above and docs\local-build.md.
pause
exit /b 1
