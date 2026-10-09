@echo off
REM Startet WebDAV-Download.ps1 ohne die Execution Policy dauerhaft zu aendern
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0WebDAV-Download.ps1" %*
pause
