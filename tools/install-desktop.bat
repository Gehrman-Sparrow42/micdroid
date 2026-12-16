@echo off
rem Build the desktop app and install it to <repo>\dist\usbmic.exe.
rem The "Start with Windows" entry points at the installed copy, so rebuilding
rem in target\ never fights with the running instance.
title USB Mic - install
cd /d "%~dp0..\desktop-rust" || exit /b 1

echo Building release...
cargo build --release
if errorlevel 1 goto :fail

echo Stopping the running instance, if any...
taskkill /IM usbmic.exe /F >nul 2>&1
timeout /t 1 /nobreak >nul

if not exist "..\dist" mkdir "..\dist"
copy /y "target\release\usbmic.exe" "..\dist\usbmic.exe" >nul
if errorlevel 1 goto :fail

echo Starting USB Mic...
start "" "..\dist\usbmic.exe"
echo Done. USB Mic is running from %~dp0..\dist\usbmic.exe
exit /b 0

:fail
echo Install failed.
pause
exit /b 1
