@echo off
setlocal EnableExtensions
title Wazi Code - Installer
cd /d "%~dp0"

echo.
echo  Wazi Code 4.0.0 (Rust) - Windows x64 installer
echo  ================================================
echo.
echo  This installs Wazi Code for your Windows account only.
echo  No administrator rights or development tools are needed.
echo.

for %%F in ("Wazi Code.exe" "opencode-cli.exe" "opencode-cli.version" "Install-Wazi.ps1") do (
  if not exist "%%~F" (
    echo  Missing %%~F - please extract the whole ZIP first, then run Install.bat again.
    pause
    exit /b 1
  )
)

rem Clear Mark-of-the-Web only on the installer script itself; Install-Wazi.ps1
rem unblocks only the explicit Wazi Code files it copies into the install folder.
powershell -NoProfile -ExecutionPolicy Bypass -Command "Unblock-File -LiteralPath '%~dp0Install-Wazi.ps1' -ErrorAction SilentlyContinue" >nul 2>&1

powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0Install-Wazi.ps1" -Launch
if errorlevel 1 (
  echo.
  echo  Installation failed - please read the message above.
  pause
  exit /b 1
)

echo.
echo  Done. Wazi Code is installed and starting now.
echo  You can also open it from the Start menu or your Desktop.
timeout /t 3 /nobreak >nul 2>&1
exit /b 0