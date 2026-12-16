@echo off
setlocal
powershell.exe -NoProfile -STA -ExecutionPolicy Bypass -File "%~dp0Play.ps1" -Restore
if errorlevel 1 (
    pause
    exit /b 1
)
pause
