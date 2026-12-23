# Installs PPM on Windows with a package manager (irm https://ppm.sh/install.ps1 | iex).
#
# It asks the npm registry which version to install, checks that version has a build for this machine, then runs
# `bun add -g` (or `npm install -g`) on @hienlh/ppm. A version with no Windows build yet (a 0.28 release before its
# win32 package is published) makes it install $FallbackVersion instead, so this script needs no edit the day the
# Windows package ships: the registry's answer flips it. It never edits PATH and never installs Bun.
#
# Options (environment variables; -DryRun works when the file is run, not piped to iex):
#   PPM_CHANNEL=stable|beta   stable follows the `latest` dist-tag (default), beta follows `next`
#   PPM_VERSION=<x.y.z>       an exact version; wins over PPM_CHANNEL
#   PPM_INSTALLER=bun|npm     the package manager to run (default bun: PPM needs it at run time anyway)
#   PPM_FALLBACK_VERSION      what a machine with no build of the target gets (default below)
#   PPM_NPM_REGISTRY          another registry (tests); default https://registry.npmjs.org
#   PPM_DRY_RUN=1             print what would run and change nothing
param([switch]$DryRun)
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
# Windows PowerShell 5.1 defaults to TLS 1.0, which the registry refuses
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$Package = "@hienlh/ppm"
$FallbackVersion = if ($env:PPM_FALLBACK_VERSION) { $env:PPM_FALLBACK_VERSION } else { "0.27.4" }
# The oldest Bun the Rust build runs under on Windows: BUN_FLOOR in ppm-sdk-host/src/host.rs
$MinBun = [version]"1.4.4"
# The oldest 0.27 that upgrades straight to 0.28 (docs/upgrade-from-0.27.md); older ones go through $FallbackVersion.
$MinTsForDirectUpgrade = [version]"0.27.3"
$Registry = if ($env:PPM_NPM_REGISTRY) { $env:PPM_NPM_REGISTRY.TrimEnd("/") } else { "https://registry.npmjs.org" }
$Channel = if ($env:PPM_CHANNEL) { $env:PPM_CHANNEL } else { "stable" }
$Installer = if ($env:PPM_INSTALLER) { $env:PPM_INSTALLER } else { "bun" }
$IsDryRun = $DryRun -or ($env:PPM_DRY_RUN -and $env:PPM_DRY_RUN -ne "0")

function Stop-Install([string]$Message) {
    # `exit` would close the window of someone who piped this to iex, so throw to the caller instead
    throw "ppm install: $Message"
}

# 1.4.4 or 0.28.0-beta.3 as a [version]; only the x.y.z part counts
function ConvertTo-PpmVersion([string]$Text) {
    $Core = ($Text.Trim() -split "-")[0]
    $Parsed = $null
    if ([version]::TryParse($Core, [ref]$Parsed)) { return $Parsed }
    return $null
}

function Invoke-Registry([string]$Path, [string]$Failure) {
    try { return Invoke-RestMethod -Uri "$Registry$Path" -UseBasicParsing } catch { Stop-Install $Failure }
}

# Windows ships x64 builds only; an ARM machine is refused rather than handed a binary nothing says runs there
$Arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
if ($Arch -ne "AMD64") { Stop-Install "PPM has no Windows build for $Arch." }
$Platform = "win32-x64"
Write-Host "Detected: $Platform"

# What to install
if ($env:PPM_VERSION) {
    $Target = $env:PPM_VERSION
} else {
    if ($Channel -eq "stable") { $Tag = "latest" }
    elseif ($Channel -eq "beta") { $Tag = "next" }
    else { Stop-Install "PPM_CHANNEL is stable or beta, not $Channel" }
    $Tags = Invoke-Registry "/-/package/$Package/dist-tags" "could not read the registry's dist-tags"
    $Target = $Tags.$Tag
    if (-not $Target) { Stop-Install "the registry has no '$Tag' dist-tag for $Package" }
}
if ($Target -notmatch '^[0-9A-Za-z.+-]+$') { Stop-Install "not a version: $Target" }

# A Rust build lists its platform packages in optionalDependencies; a TS build lists none and runs wherever Bun does
$Manifest = Invoke-Registry "/$Package/$Target" "the registry has no $Package@$Target"
$Named = @()
if ($Manifest.optionalDependencies) { $Named = @($Manifest.optionalDependencies.PSObject.Properties.Name) }
$NoBuildHere = ($Named.Count -gt 0) -and ($Named -notcontains "$Package-$Platform")
if ($NoBuildHere) {
    Write-Host "PPM $Target has no build for $Platform yet. Installing $FallbackVersion, which keeps working here."
    $Target = $FallbackVersion
}

if ($Installer -ne "bun" -and $Installer -ne "npm") { Stop-Install "PPM_INSTALLER is bun or npm, not $Installer" }
# Both lines of PPM run under Bun, so it has to be there whichever package manager installs them
if (-not (Get-Command bun -ErrorAction SilentlyContinue)) {
    Stop-Install "Bun is not installed. PPM runs under it. Install it first: irm bun.sh/install.ps1 | iex"
}
if (-not (Get-Command $Installer -ErrorAction SilentlyContinue)) { Stop-Install "$Installer is not installed" }
if (-not $NoBuildHere -and $Named.Count -gt 0) {
    $BunNow = ConvertTo-PpmVersion ((& bun --version) | Out-String)
    if ($BunNow -and $BunNow -lt $MinBun) {
        Stop-Install "Bun $BunNow is too old: PPM $Target needs $MinBun or newer. Run: bun upgrade"
    }
}

# What is installed now
$Current = ""
if (Get-Command ppm -ErrorAction SilentlyContinue) {
    try { $Current = ((& ppm --version 2>$null) | Select-Object -First 1 | Out-String).Trim() } catch { $Current = "" }
}
if ($Current -notmatch '^\d+\.\d+\.\d+') { $Current = "" }
if ($Current) {
    if ($Current -eq $Target) { Write-Host "Already installed: ppm $Current"; return }
    $CurrentV = ConvertTo-PpmVersion $Current
    $TargetV = ConvertTo-PpmVersion $Target
    $Zero28 = [version]"0.28.0"
    # Only a TS build (before 0.28) hands data over, and only from 0.26.52; the oldest go through the fallback first
    if ($CurrentV -and $TargetV -and $CurrentV -lt $Zero28 -and $TargetV -ge $Zero28 -and $CurrentV -lt $MinTsForDirectUpgrade) {
        Stop-Install "ppm $Current is older than $MinTsForDirectUpgrade. Go to $FallbackVersion first, then run this again: `$env:PPM_VERSION='$FallbackVersion'; irm https://ppm.sh/install.ps1 | iex"
    }
    Write-Host "Upgrading: ppm $Current -> $Target. Stop PPM first if it is running (ppm down)."
} else {
    Write-Host "Installing: ppm $Target"
}

# The command: the same one the app's own upgrade runs, pinned to the version chosen
if ($Installer -eq "bun") { $Words = @("add", "-g", "$Package@$Target") } else { $Words = @("install", "-g", "$Package@$Target") }
if ($env:PPM_NPM_REGISTRY) { $Words += @("--registry", $Registry) }
if ($IsDryRun) {
    Write-Host "Dry run, nothing installed. Would run: $Installer $($Words -join ' ')"
    return
}
& $Installer @Words
if ($LASTEXITCODE -ne 0) { Stop-Install "$Installer exited with code $LASTEXITCODE; nothing more was done" }

if (Get-Command ppm -ErrorAction SilentlyContinue) {
    Write-Host "Installed: ppm $(((& ppm --version 2>$null) | Select-Object -First 1 | Out-String).Trim())"
} else {
    $BinDir = (& bun pm bin -g 2>$null | Select-Object -First 1)
    if (-not $BinDir) { $BinDir = "$env:USERPROFILE\.bun\bin" }
    Write-Host "Installed, but ppm is not on PATH yet. Add $BinDir to your user PATH, then open a new terminal."
}
if (-not $Current) {
    Write-Host ""
    Write-Host "Next:  ppm init     set the port and password"
    Write-Host "       ppm start    start the server"
    Write-Host "       ppm open     open it in the browser"
    Write-Host "Docs: https://github.com/hienlh/ppm#readme"
}
