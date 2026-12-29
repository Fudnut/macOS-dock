@echo off
setlocal
echo ====================================================
echo   Uninstalling macOS Dock and Restoring Taskbar
echo ====================================================
powershell -NoProfile -ExecutionPolicy Bypass -Command ^
  "$dst = Join-Path $env:LOCALAPPDATA 'Programs\macOS-dock';" ^
  "Get-Process macos-dock -ErrorAction SilentlyContinue | ForEach-Object { $_.CloseMainWindow() | Out-Null };" ^
  "Start-Sleep -Milliseconds 700;" ^
  "Get-Process macos-dock -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue;" ^
  "$guard = Join-Path $dst 'macos-dock-guard.exe';" ^
  "if (Test-Path $guard) { Start-Process -FilePath $guard -ArgumentList '--restore' -Wait };" ^
  "Remove-ItemProperty -Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name 'macOS-dock' -ErrorAction SilentlyContinue;" ^
  "Remove-Item -Path (Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\macOS Dock') -Recurse -Force -ErrorAction SilentlyContinue;" ^
  "Remove-Item -Path (Join-Path ([Environment]::GetFolderPath('Desktop')) 'macOS Dock.lnk') -Force -ErrorAction SilentlyContinue;" ^
  "Remove-Item -Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\macOS-dock' -Recurse -Force -ErrorAction SilentlyContinue;" ^
  "Start-Sleep -Milliseconds 300;" ^
  "Remove-Item -Path $dst -Recurse -Force -ErrorAction SilentlyContinue;" ^
  "Write-Host 'Uninstalled macOS Dock and restored Windows 11 taskbar.' -ForegroundColor Green"
pause
