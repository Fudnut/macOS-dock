param(
    [string]$Version = "0.1.2",
    [switch]$SkipCargoBuild
)

$ErrorActionPreference = 'Stop'
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$distDir = Join-Path $repoRoot 'dist'
$binDir = Join-Path $repoRoot 'target\release'
$iconPath = Join-Path $repoRoot 'packaging\assets\macos-dock.ico'
$licenseRtf = Join-Path $repoRoot 'packaging\msi\License.rtf'
$wxsPath = Join-Path $repoRoot 'packaging\msi\Product.wxs'

if (-not $SkipCargoBuild) {
    Push-Location $repoRoot
    try {
        cargo build --release --workspace
        if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed" }
    } finally {
        Pop-Location
    }
}

foreach ($bin in @('macos-dock.exe', 'macos-dock-guard.exe')) {
    $p = Join-Path $binDir $bin
    if (-not (Test-Path $p)) { throw "Missing release binary: $p" }
}

# 1. Generate multi-resolution application icon
& (Join-Path $repoRoot 'packaging\assets\make-icon.ps1') -OutPath $iconPath

# Clean dist dir
if (Test-Path $distDir) { Remove-Item $distDir -Recurse -Force }
New-Item -ItemType Directory -Path $distDir -Force | Out-Null

# 2. Build portable + script-installer ZIP
$zipName = "macOS-dock-$Version-windows-x64.zip"
$zipPath = Join-Path $distDir $zipName
$stageDir = Join-Path $distDir "macOS-dock-$Version"
New-Item -ItemType Directory -Path $stageDir -Force | Out-Null

Copy-Item (Join-Path $binDir 'macos-dock.exe') $stageDir
Copy-Item (Join-Path $binDir 'macos-dock-guard.exe') $stageDir
Copy-Item $iconPath $stageDir
Copy-Item (Join-Path $repoRoot 'packaging\portable\Install-macOS-Dock.cmd') $stageDir
Copy-Item (Join-Path $repoRoot 'packaging\portable\Uninstall-macOS-Dock.cmd') $stageDir
Copy-Item (Join-Path $repoRoot 'packaging\portable\Restore-Windows-Taskbar.cmd') $stageDir
Copy-Item (Join-Path $repoRoot 'README.md') $stageDir
Copy-Item (Join-Path $repoRoot 'LICENSE') $stageDir
Copy-Item (Join-Path $repoRoot 'THIRD-PARTY-NOTICES.md') $stageDir

Compress-Archive -Path (Join-Path $stageDir '*') -DestinationPath $zipPath -CompressionLevel Optimal
Remove-Item $stageDir -Recurse -Force
Write-Output "Built ZIP: $zipPath"

# 3. Build native Windows Installer (.msi) with WiX v5
$msiName = "macOS-dock-$Version-x64.msi"
$msiPath = Join-Path $distDir $msiName
$wixExe = Get-Command wix -ErrorAction SilentlyContinue
if (-not $wixExe) {
    throw "WiX CLI (wix) not found on PATH"
}

$uiExtVer = Get-ChildItem (Join-Path $env:USERPROFILE '.wix\extensions\WixToolset.UI.wixext') -Directory -ErrorAction SilentlyContinue |
    Sort-Object Name -Descending |
    Select-Object -First 1
$uiExtArg = if ($uiExtVer) { "WixToolset.UI.wixext/$($uiExtVer.Name)" } else { 'WixToolset.UI.wixext' }

& $wixExe.Source build `
    -arch x64 `
    -ext $uiExtArg `
    -d "Version=$Version" `
    -d "BinDir=$binDir" `
    -d "RepoDir=$repoRoot" `
    -d "IconPath=$iconPath" `
    -d "LicenseRtf=$licenseRtf" `
    -o $msiPath `
    $wxsPath

if ($LASTEXITCODE -ne 0) {
    throw "WiX MSI build failed with exit code $LASTEXITCODE"
}
Write-Output "Built MSI: $msiPath"

# 4. Generate SHA256SUMS.txt
$sumsPath = Join-Path $distDir 'SHA256SUMS.txt'
$lines = foreach ($f in @($msiPath, $zipPath)) {
    $h = (Get-FileHash -Path $f -Algorithm SHA256).Hash.ToLowerInvariant()
    "$h  $(Split-Path -Leaf $f)"
}
$lines | Set-Content -Path $sumsPath -Encoding ascii
Get-Item $msiPath, $zipPath, $sumsPath | Select-Object Name, @{N='KB';E={[math]::Round($_.Length/1KB,1)}} | Format-Table -AutoSize
