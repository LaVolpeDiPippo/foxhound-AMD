@echo off
setlocal DisableDelayedExpansion
powershell.exe -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\build-windows.ps1" %*
set "RC=%ERRORLEVEL%"
echo.
if "%RC%"=="0" echo Build terminata. Premi un tasto per chiudere.
if not "%RC%"=="0" echo Build fallita. Premi un tasto per chiudere.
pause >nul
exit /b %RC%
