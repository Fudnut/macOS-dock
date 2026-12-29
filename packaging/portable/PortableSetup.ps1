param(
    [Parameter(Mandatory)]
    [ValidateSet('Install', 'Uninstall')]
    [string]$Action
)

$ErrorActionPreference = 'Stop'
$version = '@VERSION@'
$dst = Join-Path $env:LOCALAPPDATA 'Programs\macOS-dock'
$menu = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\macOS Dock'
$desktop = [Environment]::GetFolderPath('Desktop')
$exe = Join-Path $dst 'macos-dock.exe'
$guard = Join-Path $dst 'macos-dock-guard.exe'
$icon = Join-Path $dst 'macos-dock.ico'
$uninstall = Join-Path $dst 'Uninstall-macOS-Dock.cmd'
$key = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\macOS-dock'
$files = @(
    'macos-dock.exe', 'macos-dock-guard.exe', 'macos-dock.ico',
    'Uninstall-macOS-Dock.cmd', 'Restore-Windows-Taskbar.cmd', 'PortableSetup.ps1',
    'README.md', 'LICENSE', 'THIRD-PARTY-NOTICES.md'
)
$shortcuts = @(
    @{ Path = Join-Path $menu 'macOS Dock.lnk'; Target = $exe }
    @{ Path = Join-Path $menu 'Restore Windows Taskbar.lnk'; Target = $guard; Args = '--restore' }
    @{ Path = Join-Path $menu 'Uninstall macOS Dock.lnk'; Target = $uninstall }
    @{ Path = Join-Path $desktop 'macOS Dock.lnk'; Target = $exe }
)

function Remove-EmptyDirectory([string]$Directory) {
    if ([IO.Directory]::Exists($Directory) -and [IO.Directory]::GetFileSystemEntries($Directory).Length -eq 0) {
        [IO.Directory]::Delete($Directory, $false)
    }
}

function Stop-InstalledDock {
    foreach ($process in (Get-Process -Name 'macos-dock' -ErrorAction SilentlyContinue)) {
        if ($process.Path -ne $exe) { continue }
        [void]$process.CloseMainWindow()
        if (-not $process.WaitForExit(2500)) {
            Stop-Process -InputObject $process -Force
            if (-not $process.WaitForExit(2500)) { throw 'The installed dock is still running.' }
        }
    }
    # Give its watchdog time to finish restoring the taskbar before replacing files.
    foreach ($process in (Get-Process -Name 'macos-dock-guard' -ErrorAction SilentlyContinue)) {
        if ($process.Path -eq $guard -and -not $process.WaitForExit(5000)) {
            throw 'The taskbar guard is still running. Close the dock and try again.'
        }
    }
}

if ($Action -eq 'Install') {
    foreach ($file in $files) {
        if (-not [IO.File]::Exists((Join-Path $PSScriptRoot $file))) {
            throw "Missing required package file $file. Extract the entire ZIP before installing."
        }
    }
}
$registered = Test-Path -LiteralPath $key
$location = if ($registered) { (Get-Item -LiteralPath $key).GetValue('InstallLocation') }
$installedFiles = @($files | ForEach-Object { Join-Path $dst $_ })
if ($location -ne $dst -and ($Action -eq 'Uninstall' -or $registered -or ($installedFiles | Where-Object { [IO.File]::Exists($_) }))) {
    throw 'No matching portable installation. Use the original installer to manage this copy.'
}
foreach ($path in @($dst, $menu) + $shortcuts.Path + $installedFiles) {
    if ((Test-Path -LiteralPath $path) -and ((Get-Item -LiteralPath $path -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Refusing to modify a redirected installation path $path"
    }
}

$shell = New-Object -ComObject WScript.Shell
if ($Action -eq 'Install') {
    foreach ($entry in $shortcuts) {
        if ([IO.File]::Exists($entry.Path) -and $shell.CreateShortcut($entry.Path).TargetPath -ne $entry.Target) {
            throw "A shortcut for another application already exists at $($entry.Path)"
        }
    }
}
Stop-InstalledDock
if ($Action -eq 'Install') {
    [void][IO.Directory]::CreateDirectory($dst)
    [void][IO.Directory]::CreateDirectory($menu)
    # Record ownership before copying so an interrupted installation can be retried.
    if (-not $registered) { [void](New-Item -Path $key -Force) }
    Set-ItemProperty -LiteralPath $key -Name InstallLocation -Value $dst
    foreach ($file in $files) {
        [IO.File]::Copy((Join-Path $PSScriptRoot $file), (Join-Path $dst $file), $true)
    }
    foreach ($entry in $shortcuts) {
        $link = $shell.CreateShortcut($entry.Path)
        $link.TargetPath = $entry.Target
        $link.Arguments = [string]$entry.Args
        $link.WorkingDirectory = $dst
        $link.IconLocation = $icon
        $link.Save()
    }
    Set-ItemProperty -LiteralPath $key -Name DisplayName -Value 'macOS Dock for Windows 11'
    Set-ItemProperty -LiteralPath $key -Name DisplayVersion -Value $version
    Set-ItemProperty -LiteralPath $key -Name Publisher -Value 'Fudnut'
    Set-ItemProperty -LiteralPath $key -Name DisplayIcon -Value $icon
    Set-ItemProperty -LiteralPath $key -Name UninstallString -Value ('"' + $uninstall + '"')
    Start-Process -FilePath $exe -WorkingDirectory $dst
    Write-Host "Installed macOS Dock in $dst"
} else {
    if ([IO.File]::Exists($guard)) {
        $restore = Start-Process -FilePath $guard -ArgumentList '--restore' -Wait -PassThru
        if ($restore.ExitCode -ne 0) { throw 'Taskbar restoration failed.' }
    }
    $run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    if (Test-Path -LiteralPath $run) {
        $command = (Get-Item -LiteralPath $run).GetValue('macOS-dock')
        if ($command -eq $exe -or $command -eq ('"' + $exe + '"')) {
            Remove-ItemProperty -LiteralPath $run -Name 'macOS-dock'
        }
    }
    foreach ($entry in $shortcuts) {
        if ([IO.File]::Exists($entry.Path) -and $shell.CreateShortcut($entry.Path).TargetPath -eq $entry.Target) {
            [IO.File]::Delete($entry.Path)
        }
    }
    foreach ($path in $installedFiles) { [IO.File]::Delete($path) }
    Remove-EmptyDirectory $menu
    Remove-EmptyDirectory $dst
    Remove-Item -LiteralPath $key
    Write-Host 'Uninstalled macOS Dock. Settings and unrelated files were preserved.'
}
