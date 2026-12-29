@echo off
setlocal DisableDelayedExpansion
"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy RemoteSigned -File "%~dp0PortableSetup.ps1" -Action Install
if errorlevel 1 echo Install failed. Review the error above.
exit /b %errorlevel%
