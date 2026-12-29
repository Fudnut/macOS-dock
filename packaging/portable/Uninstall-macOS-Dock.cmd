@echo off
setlocal DisableDelayedExpansion
rem Leave the batch context and install folder before setup removes them.
(goto) 2>nul & cd /d "%SystemRoot%" && "%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy RemoteSigned -File "%~dp0PortableSetup.ps1" -Action Uninstall
