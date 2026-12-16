@echo off
setlocal
powershell.exe -NoProfile -STA -ExecutionPolicy Bypass -File "%~dp0Setup.ps1" 
if errorlevel 1 (
    pause
    exit /b 1
)
pause
