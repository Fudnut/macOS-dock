@echo off
setlocal
echo ====================================================
echo   Installing macOS Dock for Windows 11
echo ====================================================
powershell -NoProfile -ExecutionPolicy Bypass -Command ^
  "$ErrorActionPreference='Stop';" ^
  "$src = '%~dp0'.TrimEnd('\');" ^
  "$dst = Join-Path $env:LOCALAPPDATA 'Programs\macOS-dock';" ^
  "Get-Process macos-dock -ErrorAction SilentlyContinue | ForEach-Object { $_.CloseMainWindow() | Out-Null };" ^
  "Start-Sleep -Milliseconds 600;" ^
  "Get-Process macos-dock -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue;" ^
  "New-Item -ItemType Directory -Path $dst -Force | Out-Null;" ^
  "foreach ($f in @('macos-dock.exe','macos-dock-guard.exe','macos-dock.ico','Uninstall-macOS-Dock.cmd','Restore-Windows-Taskbar.cmd','README.md','LICENSE','THIRD-PARTY-NOTICES.md')) {" ^
  "  $p = Join-Path $src $f; if (Test-Path $p) { Copy-Item $p (Join-Path $dst $f) -Force }" ^
  "};" ^
  "$ws = New-Object -ComObject WScript.Shell;" ^
  "$sm = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\macOS Dock';" ^
  "New-Item -ItemType Directory -Path $sm -Force | Out-Null;" ^
  "$s1 = $ws.CreateShortcut((Join-Path $sm 'macOS Dock.lnk')); $s1.TargetPath = Join-Path $dst 'macos-dock.exe'; $s1.WorkingDirectory = $dst; $s1.IconLocation = Join-Path $dst 'macos-dock.ico'; $s1.Save();" ^
  "$s2 = $ws.CreateShortcut((Join-Path $sm 'Restore Windows Taskbar.lnk')); $s2.TargetPath = Join-Path $dst 'macos-dock-guard.exe'; $s2.Arguments = '--restore'; $s2.WorkingDirectory = $dst; $s2.IconLocation = Join-Path $dst 'macos-dock.ico'; $s2.Save();" ^
  "$s3 = $ws.CreateShortcut((Join-Path $sm 'Uninstall macOS Dock.lnk')); $s3.TargetPath = Join-Path $dst 'Uninstall-macOS-Dock.cmd'; $s3.WorkingDirectory = $dst; $s3.Save();" ^
  "$desk = [Environment]::GetFolderPath('Desktop');" ^
  "$sd = $ws.CreateShortcut((Join-Path $desk 'macOS Dock.lnk')); $sd.TargetPath = Join-Path $dst 'macos-dock.exe'; $sd.WorkingDirectory = $dst; $sd.IconLocation = Join-Path $dst 'macos-dock.ico'; $sd.Save();" ^
  "$ukey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\macOS-dock';" ^
  "New-Item -Path $ukey -Force | Out-Null;" ^
  "Set-ItemProperty $ukey DisplayName 'macOS Dock for Windows 11';" ^
  "Set-ItemProperty $ukey DisplayVersion '0.1.2';" ^
  "Set-ItemProperty $ukey Publisher 'Fudnut';" ^
  "Set-ItemProperty $ukey InstallLocation $dst;" ^
  "Set-ItemProperty $ukey DisplayIcon (Join-Path $dst 'macos-dock.ico');" ^
  "Set-ItemProperty $ukey UninstallString ('\"' + (Join-Path $dst 'Uninstall-macOS-Dock.cmd') + '\"');" ^
  "Write-Host 'Installed to:' $dst -ForegroundColor Green;" ^
  "Start-Process -FilePath (Join-Path $dst 'macos-dock.exe') -WorkingDirectory $dst"
echo.
echo Done! macOS Dock is now installed and running.
echo Right-click the dock to change edge (Top/Bottom/Left/Right), style, or settings.
pause
