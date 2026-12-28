@echo off
rem Builds the installer totem-tray.msi, only with what is a part of Windows.
set "work=%~dp0..\target\tray"
if not exist "%work%" mkdir "%work%"
"%WINDIR%\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /target:winexe /optimize+ "/win32icon:%~dp0totem-tray.ico" "/out:%work%\totem-tray.exe" "%~dp0TotemTray.cs"
if not errorlevel 1 powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0build-msi.ps1"
if errorlevel 1 pause
