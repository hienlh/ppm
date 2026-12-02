<#
.SYNOPSIS
  Installs the PPM Console Host spike. Run from an elevated PowerShell (UAC), inside RDP.

.DESCRIPTION
  Changes exactly these things, each recorded in install-record.json before it is made, so
  uninstall.ps1 can undo a partial install too:
    1. folder  C:\Program Files\PPM Console Host Spike  (SYSTEM and Administrators; users may only
       run the exe, so anyone can send `off`; config and logs stay admin-only)
    2. service PPMConsoleHostSpike, LocalSystem, start type Manual, no recovery actions
    3. firewall rule PPM-ConsoleHostSpike-8444: inbound TCP 8444, Tailscale interface, this exe only
  Does not start the service. Prints the one-time access code once; only its SHA-256 is stored.
  The install expires after -ExpiryHours (default 2, at most 4): the service then refuses to start.

  -CheckOnly runs every read-only check (no administrator needed) and stops before changing anything.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File .\install.ps1 -Source .\dist
#>
[CmdletBinding()]
param(
  # Defaults to this script's own folder, resolved in the body: Windows PowerShell 5.1 leaves the
  # script-root variable empty while it evaluates parameter defaults.
  [string]$Source,
  [ValidateRange(0.1, 4)][double]$ExpiryHours = 2,
  [switch]$CheckOnly
)
$ErrorActionPreference = 'Stop'
if (-not $Source) { $Source = Split-Path -Parent $MyInvocation.MyCommand.Path }
if (-not $Source) { throw 'Cannot tell which folder holds the exe; pass -Source <folder>.' }

$ServiceName = 'PPMConsoleHostSpike'
$RuleName = 'PPM-ConsoleHostSpike-8444'
$InstallDir = Join-Path $env:ProgramFiles 'PPM Console Host Spike'
$ExeName = 'ppm-console-host-spike.exe'
$Record = Join-Path $InstallDir 'install-record.json'

if (-not [Environment]::Is64BitProcess) { throw 'Run this from 64-bit PowerShell (32-bit PowerShell sees a different Program Files).' }
$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $CheckOnly -and -not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
  throw 'Run this from an elevated PowerShell.'
}
$exeSource = Join-Path $Source $ExeName
if (-not (Test-Path -LiteralPath $exeSource)) { throw "Not found: $exeSource" }
if (Get-Service -Name $ServiceName -ErrorAction SilentlyContinue) { throw "Service $ServiceName already exists. Run uninstall.ps1 first." }
if (Test-Path -LiteralPath $InstallDir) { throw "$InstallDir already exists. Run uninstall.ps1 first." }
if (Get-NetFirewallRule -Name $RuleName -ErrorAction SilentlyContinue) { throw "Firewall rule $RuleName already exists. Run uninstall.ps1 first." }
if (-not (Get-NetAdapter -Name 'Tailscale' -ErrorAction SilentlyContinue)) { throw 'No network adapter named Tailscale.' }

if ($CheckOnly) {
  Write-Host 'Check only: every check passed. Nothing was changed.'
  Write-Host ("  exe:     {0}" -f $exeSource)
  Write-Host ("  SHA-256: {0}" -f (Get-FileHash -LiteralPath $exeSource -Algorithm SHA256).Hash.ToLowerInvariant())
  Write-Host ("  would create {0}, service {1} (Manual), firewall rule {2}" -f $InstallDir, $ServiceName, $RuleName)
  exit 0
}

$state = [ordered]@{
  version = 1
  installedAt = (Get-Date).ToUniversalTime().ToString('o')
  installDir = $InstallDir
  service = $null
  firewallRule = $null
  sasPolicy = $null
  startMode = $null
}
function Save-Record {
  $state | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $Record -Encoding UTF8
}

# 1. Folder, locked to SYSTEM and Administrators before anything sensitive is written into it.
New-Item -ItemType Directory -Path $InstallDir | Out-Null
& icacls.exe $InstallDir /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'icacls failed; run uninstall.ps1.' }
Save-Record
Copy-Item -LiteralPath $exeSource -Destination (Join-Path $InstallDir $ExeName)
$exe = Join-Path $InstallDir $ExeName
# Users may open the folder itself (not its contents) and run the exe, so `<exe> off` works from a
# normal shell. config.json and logs\ keep the folder's SYSTEM + Administrators only access.
& icacls.exe $InstallDir /grant '*S-1-5-32-545:(RX)' | Out-Null
& icacls.exe $exe /grant '*S-1-5-32-545:(RX)' | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'icacls failed; run uninstall.ps1.' }
$exeHash = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash.ToLowerInvariant()

# Access code: 32 random bytes, base64url. Only the hash is kept.
$bytes = New-Object byte[] 32
[Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($bytes)
$code = [Convert]::ToBase64String($bytes).TrimEnd('=').Replace('+', '-').Replace('/', '_')
$sha = [Security.Cryptography.SHA256]::Create()
$codeHash = -join ($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($code)) | ForEach-Object { $_.ToString('x2') })
$now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
$config = [ordered]@{
  version = 1
  codeSha256 = $codeHash
  port = 8444
  installedAt = $now
  expiresAt = $now + [int64]($ExpiryHours * 3600)
  capture = 'gdi'
}
$config | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $InstallDir 'config.json') -Encoding UTF8

# 2. Service: Manual start, LocalSystem (New-Service's default account), no recovery actions.
$state.service = $ServiceName
$state.startMode = 'Manual'
Save-Record
New-Service -Name $ServiceName -BinaryPathName "`"$exe`" service" -DisplayName 'PPM Console Host Spike' `
  -Description 'Test build: views and clicks the sign-in, lock and UAC screens over Tailscale. Expires on its own.' `
  -StartupType Manual | Out-Null

# 3. Firewall: port 8444, Tailscale interface only, this exe only.
$state.firewallRule = $RuleName
Save-Record
New-NetFirewallRule -Name $RuleName -DisplayName 'PPM Console Host Spike (Tailscale 8444)' -Direction Inbound `
  -Protocol TCP -LocalPort 8444 -InterfaceAlias 'Tailscale' -Program $exe -Action Allow -Profile Any | Out-Null

$state.exeSha256 = $exeHash
$state.expiresAt = $config.expiresAt
Save-Record

# The access code gets a screen of its own and is wiped before the summary appears, so the
# screenshot people take of the result never contains it.
Write-Host ''
Write-Host 'Installed. The access code is shown once, on a screen of its own.'
Write-Host 'Do NOT take a screenshot while it is shown. Press Enter to show it.'
[void](Read-Host)
Clear-Host
Write-Host 'Access code (shown once, not stored). Do NOT take a screenshot now.'
Write-Host ''
Write-Host "  $code"
Write-Host ''
Write-Host 'Write it down, then press Enter to hide it.'
[void](Read-Host)
Clear-Host
$code = $null

Write-Host 'Installed. The service is NOT running.'
Write-Host 'The access code was shown and hidden; it is not stored anywhere.'
Write-Host ("Expires: {0} (local time)" -f ([DateTimeOffset]::FromUnixTimeSeconds($config.expiresAt).LocalDateTime))
Write-Host ("exe SHA-256: {0}" -f $exeHash)
Write-Host ''
Write-Host 'Start:     sc.exe start PPMConsoleHostSpike   (stops by itself after 15 minutes)'
Write-Host ('Turn off:  sc.exe stop PPMConsoleHostSpike   or, from any shell:   & "' + $exe + '" off')
Write-Host ('Uninstall: powershell -ExecutionPolicy Bypass -File "' + (Join-Path $PSScriptRoot 'uninstall.ps1') + '"')
