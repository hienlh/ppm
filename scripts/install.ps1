$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
# PowerShell 5.1 defaults to TLS 1.0 — GitHub requires TLS 1.2
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$Repo = "hienlh/ppm"
$InstallDir = if ($env:PPM_INSTALL_DIR) { $env:PPM_INSTALL_DIR } else { "$env:USERPROFILE\.ppm\bin" }
$Artifact = "ppm-windows-x64.exe"

# Throws unless the archive's SHA-256 is the one the release's SHA256SUMS lists for $FileName.
# A missing entry is a failure too: an archive nothing vouches for is never installed.
function Assert-PpmChecksum([string]$ArchivePath, [string]$SumsText, [string]$FileName) {
    $Expected = $null
    foreach ($Line in $SumsText -split "`r?`n") {
        if ($Line.Trim() -match '^([0-9a-fA-F]{64})\s+\*?(.+)$' -and $Matches[2].Trim() -eq $FileName) {
            $Expected = $Matches[1].ToLower()
            break
        }
    }
    if (-not $Expected) { throw "SHA256SUMS has no entry for $FileName" }
    $Actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $ArchivePath).Hash.ToLower()
    if ($Actual -ne $Expected) { throw "checksum mismatch for ${FileName}: expected $Expected, got $Actual" }
}

Write-Host "Detected: windows/x64"

# Check current version
$Current = ""
if (Test-Path "$InstallDir\ppm.exe") {
    try { $Current = & "$InstallDir\ppm.exe" --version 2>$null } catch {}
}

# Get latest release
Write-Host "Fetching latest release..."
$Release = Invoke-RestMethod "https://api.github.com/repos/$Repo/releases/latest"
$Tag = $Release.tag_name
if (-not $Tag) { Write-Host "Failed to fetch latest release"; exit 1 }
$Latest = $Tag -replace "^v", ""

# Check if upgrade needed
if ($Current -eq $Latest) {
    Write-Host "Already up to date: v$Current"
    exit 0
}
if ($Current) {
    Write-Host "Upgrading: v$Current -> v$Latest"
} else {
    Write-Host "Installing: v$Latest"
}

# Download and extract archive
$Archive = "ppm-windows-x64"
$Url = "https://github.com/$Repo/releases/download/$Tag/${Archive}.zip"
Write-Host "Downloading ${Archive}.zip..."
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
$TmpZip = "$env:TEMP\ppm-install.zip"
& curl.exe -fSL# --ssl-no-revoke -o $TmpZip $Url
if ($LASTEXITCODE -ne 0) {
    Write-Host "Download failed. Binary may not be available for this version."
    Write-Host "Try installing via: bunx @hienlh/ppm start"
    exit 1
}
# Verify the archive against the release's SHA256SUMS before anything is extracted
$TmpSums = "$env:TEMP\ppm-install-SHA256SUMS"
& curl.exe -fsSL --ssl-no-revoke -o $TmpSums "https://github.com/$Repo/releases/download/$Tag/SHA256SUMS"
if ($LASTEXITCODE -ne 0) {
    Remove-Item $TmpZip, $TmpSums -ErrorAction SilentlyContinue
    Write-Host "Could not download SHA256SUMS for $Tag. Nothing was installed."
    exit 1
}
try {
    Assert-PpmChecksum $TmpZip (Get-Content -Raw -LiteralPath $TmpSums) "${Archive}.zip"
} catch {
    Remove-Item $TmpZip, $TmpSums -ErrorAction SilentlyContinue
    Write-Host "Checksum verification failed: $($_.Exception.Message)"
    Write-Host "Nothing was installed."
    exit 1
}
Remove-Item $TmpSums -ErrorAction SilentlyContinue
Write-Host "Checksum OK"
# Extract ppm.exe + web/ into install dir
$TmpDir = "$env:TEMP\ppm-extract"
Remove-Item $TmpDir -Recurse -ErrorAction SilentlyContinue
Expand-Archive -Path $TmpZip -DestinationPath $TmpDir -Force
# Move contents from nested folder to install dir
$Nested = Get-ChildItem $TmpDir | Select-Object -First 1
Copy-Item "$($Nested.FullName)\*" -Destination $InstallDir -Recurse -Force
Remove-Item $TmpZip, $TmpDir -Recurse -ErrorAction SilentlyContinue

# Show changelog
Write-Host ""
Write-Host "========== Changelog =========="
try {
    $Changelog = Invoke-RestMethod "https://raw.githubusercontent.com/$Repo/$Tag/CHANGELOG.md" -ErrorAction Stop
    if ($Current) {
        $Print = $false
        foreach ($Line in $Changelog -split "`n") {
            if ($Line -match "^## \[(.+?)\]") {
                if ($Matches[1] -eq $Current) { break }
                $Print = $true
            }
            if ($Print) { Write-Host $Line }
        }
    } else {
        $Count = 0
        foreach ($Line in $Changelog -split "`n") {
            if ($Line -match "^## \[") { $Count++ }
            if ($Count -gt 1) { break }
            if ($Count -eq 1) { Write-Host $Line }
        }
    }
} catch {
    Write-Host "(changelog unavailable)"
}
Write-Host "================================"

Write-Host ""
if ($Current) {
    Write-Host "Upgraded ppm v$Current -> v$Latest"
} else {
    Write-Host "Installed ppm v$Latest to $InstallDir\ppm.exe"
}

# Add to PATH
$UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
if ($UserPath -notlike "*$InstallDir*") {
    [Environment]::SetEnvironmentVariable("Path", "$InstallDir;$UserPath", "User")
    $env:Path = "$InstallDir;$env:Path"
    Write-Host "Added to PATH. Restart your terminal to use ppm."
}

# Getting started (fresh install)
if (-not $Current) {
    Write-Host ""
    Write-Host "========== Getting Started =========="
    Write-Host "1. Restart your terminal"
    Write-Host "2. Run the setup wizard:"
    Write-Host "     ppm init"
    Write-Host "3. Start the server:"
    Write-Host "     ppm start"
    Write-Host "4. Open in browser:"
    Write-Host "     ppm open"
    Write-Host ""
    Write-Host "For remote access (public URL via Cloudflare tunnel):"
    Write-Host "     ppm start --share"
    Write-Host ""
    Write-Host "Docs: https://github.com/$Repo#readme"
    Write-Host "====================================="
}
