@echo off
rem Builds totem-tray.exe with the compiler that is a part of Windows.
"%WINDIR%\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /target:winexe /optimize+ "/out:%~dp0..\totem-tray.exe" "%~dp0TotemTray.cs"
if errorlevel 1 pause
