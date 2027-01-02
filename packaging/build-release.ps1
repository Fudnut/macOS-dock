param(
    [ValidatePattern('\A[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,5}\z')]
    [string]$Version = '0.1.16',
    [switch]$SkipCargoBuild,
    [ValidatePattern('\A[0-9a-fA-F]{40}\z')]
    [string]$CertificateThumbprint,
    [switch]$AllowUnsigned
)

$ErrorActionPreference = 'Stop'
$parts = $Version.Split('.')
if ([int]$parts[0] -gt 255 -or [int]$parts[1] -gt 255 -or [int]$parts[2] -gt 65535) {
    throw 'Version is outside the MSI version range.'
}
if ($AllowUnsigned -and $CertificateThumbprint) { throw 'Choose either signing or an unsigned local build.' }
if (-not $AllowUnsigned) {
    if (-not $CertificateThumbprint) {
        throw 'A release requires -CertificateThumbprint. Use -AllowUnsigned only for local testing.'
    }
    $cert = Get-Item -LiteralPath "Cert:\CurrentUser\My\$CertificateThumbprint"
    if (-not $cert.HasPrivateKey) { throw 'Missing private key for signing.' }
    $sdk = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
    $signTool = Get-ChildItem -LiteralPath $sdk -Directory |
        Where-Object { $_.Name -match '^10\.0\.\d+\.\d+$' } |
        Sort-Object { [version]$_.Name } -Descending |
        ForEach-Object { Join-Path $_.FullName 'x64\signtool.exe' } |
        Where-Object { [IO.File]::Exists($_) } | Select-Object -First 1
    if (-not $signTool) { throw 'Install the Windows SDK signing tools.' }
}

function Set-ReleaseSignature([string]$File) {
    if ($AllowUnsigned) { return }
    & $signTool sign /sha1 $CertificateThumbprint /fd SHA256 /tr 'http://timestamp.digicert.com' /td SHA256 $File
    if ($LASTEXITCODE -ne 0) { throw "Signing failed for $File" }
    & $signTool verify /pa /all /tw $File
    if ($LASTEXITCODE -ne 0) { throw "Signature verification failed for $File" }
    $signature = Get-AuthenticodeSignature -LiteralPath $File
    if ($signature.Status -ne 'Valid' -or -not $signature.TimeStamperCertificate -or
        $signature.SignerCertificate.Thumbprint -ne $CertificateThumbprint) {
        throw "Unexpected signer or missing timestamp on $File"
    }
}

$repoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$distDir = Join-Path $repoRoot 'dist'
$binDir = Join-Path $repoRoot 'target\release'
$licenseRtf = Join-Path $PSScriptRoot 'msi\License.rtf'
$wxsPath = Join-Path $PSScriptRoot 'msi\Product.wxs'
$wixExe = (Get-Command wix -CommandType Application -ErrorAction Stop).Source
$uiExtVer = Get-ChildItem -LiteralPath (Join-Path $env:USERPROFILE '.wix\extensions\WixToolset.UI.wixext') -Directory -ErrorAction SilentlyContinue |
    Sort-Object Name -Descending | Select-Object -First 1
$uiExtArg = if ($uiExtVer) { "WixToolset.UI.wixext/$($uiExtVer.Name)" } else { 'WixToolset.UI.wixext' }

if (-not $SkipCargoBuild) {
    Push-Location -LiteralPath $repoRoot
    try {
        cargo build --locked --release --workspace
        if ($LASTEXITCODE -ne 0) { throw 'Cargo release build failed.' }
    } finally {
        Pop-Location
    }
}

# Keep existing releases and unrelated files intact. Sign only fresh staged copies.
if ($AllowUnsigned) {
    Write-Warning 'Unsigned local test build. Do not distribute.'
    $outputDir = Join-Path $distDir 'unsigned'
} else {
    $outputDir = $distDir
}
foreach ($dir in @($distDir, $outputDir)) {
    if ([IO.Directory]::CreateDirectory($dir).Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw "Refusing to stage in a redirected output directory $dir"
    }
}
$stage = [IO.Path]::GetFullPath((Join-Path $outputDir ('.stage-' + [guid]::NewGuid().ToString('N'))))
if ([IO.Path]::GetDirectoryName($stage) -ne $outputDir -or (Test-Path -LiteralPath $stage)) {
    throw 'Invalid release staging directory.'
}
[void][IO.Directory]::CreateDirectory($stage)
try {
    $payload = Join-Path $stage 'payload'
    [void][IO.Directory]::CreateDirectory($payload)
    $iconPath = Join-Path $payload 'macos-dock.ico'
    & (Join-Path $PSScriptRoot 'assets\make-icon.ps1') -OutPath $iconPath
    foreach ($bin in @('macos-dock.exe', 'macos-dock-guard.exe')) {
        Copy-Item -LiteralPath (Join-Path $binDir $bin) -Destination $payload
        Set-ReleaseSignature (Join-Path $payload $bin)
    }
    foreach ($file in @('Install-macOS-Dock.cmd', 'Uninstall-macOS-Dock.cmd', 'Restore-Windows-Taskbar.cmd')) {
        Copy-Item -LiteralPath (Join-Path $PSScriptRoot "portable\$file") -Destination $payload
    }
    $setup = Join-Path $payload 'PortableSetup.ps1'
    $scriptText = [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'portable\PortableSetup.ps1'))
    [IO.File]::WriteAllText($setup, $scriptText.Replace('@VERSION@', $Version), [Text.Encoding]::UTF8)
    Set-ReleaseSignature $setup
    foreach ($file in @('README.md', 'LICENSE', 'THIRD-PARTY-NOTICES.md')) {
        Copy-Item -LiteralPath (Join-Path $repoRoot $file) -Destination $payload
    }

    $zipPath = Join-Path $stage "macOS-dock-$Version-windows-x64.zip"
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [IO.Compression.ZipFile]::CreateFromDirectory($payload, $zipPath)
    $msiPath = Join-Path $stage "macOS-dock-$Version-x64.msi"
    $wixArgs = @(
        'build', '-arch', 'x64', '-ext', $uiExtArg, '-pdbtype', 'none',
        '-d', "Version=$Version", '-d', "BinDir=$payload", '-d', "RepoDir=$repoRoot",
        '-d', "IconPath=$iconPath", '-d', "LicenseRtf=$licenseRtf", '-o', $msiPath, $wxsPath
    )
    & $wixExe @wixArgs
    if ($LASTEXITCODE -ne 0) { throw "WiX build failed with exit code $LASTEXITCODE" }
    Set-ReleaseSignature $msiPath

    $sums = Join-Path $stage 'SHA256SUMS.txt'
    $lines = foreach ($file in @($msiPath, $zipPath)) {
        $hash = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant()
        "$hash  $([IO.Path]::GetFileName($file))"
    }
    Set-Content -LiteralPath $sums -Value $lines -Encoding ascii
    foreach ($file in @($msiPath, $zipPath, $sums)) {
        $destination = Join-Path $outputDir ([IO.Path]::GetFileName($file))
        if ((Test-Path -LiteralPath $destination) -and ((Get-Item -LiteralPath $destination -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw "Refusing to replace a redirected release file $destination"
        }
        [IO.File]::Copy($file, $destination, $true)
        Write-Output "Built $destination"
    }
} finally {
    if ([IO.Path]::GetDirectoryName($stage) -eq $outputDir -and
        -not ((Get-Item -LiteralPath $stage -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        Remove-Item -LiteralPath $stage -Recurse -Force
    }
}
