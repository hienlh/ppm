<#
.SYNOPSIS
  Installs PPM Console Host. Run from an elevated 64-bit PowerShell.

.DESCRIPTION
  A test install by default: it expires after -ExpiryHours (2, at most 4), every run stops after
  15 minutes, the service starts only by hand. -Real makes the permanent install: no expiry, no
  run limit, starts with Windows (Automatic) and restarts after a failure (Recovery).

  Changes exactly these things, each written to install-record.json before it is made, so
  uninstall.ps1 can undo a partial install too:
    1. C:\ProgramData\PPM Console Host   config.json, state\ (passkeys, lockouts), logs\, the record.
       SYSTEM and Administrators only.
    2. C:\Program Files\PPM Console Host\ppm-console-host.exe
       SYSTEM and Administrators full; users may run the exe (so `off` and `status` work from a
       normal shell) and nothing else.
    3. service PPMConsoleHost, LocalSystem. Manual, or Automatic + Recovery with -Real.
    4. firewall rule PPM-ConsoleHost-8444: inbound TCP 8444, Tailscale interface, this exe only.
    5. with -Sas only: SoftwareSASGeneration = 1 (services may send Ctrl+Alt+Del), previous value kept.
  Then starts the service (unless -NoStart) and shows enrollment codes on a screen of their own,
  never in the summary.

  -CheckOnly runs every read-only check (no administrator needed) and changes nothing.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File .\install.ps1 -Source .\dist
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File .\install.ps1 -Source .\dist -Real -Sas
#>
[CmdletBinding()]
param(
  # Defaults to this script's own folder, resolved in the body: Windows PowerShell 5.1 leaves the
  # script-root variable empty while it evaluates parameter defaults.
  [string]$Source,
  [switch]$Real,
  [ValidateRange(0.1, 4.0)][double]$ExpiryHours = 2,
  [ValidateSet('on', 'off')][string]$Relay = 'on',
  [switch]$Sas,
  [switch]$NoStart,
  [switch]$CheckOnly
)
$ErrorActionPreference = 'Stop'
. (Join-Path (Split-Path -Parent $MyInvocation.MyCommand.Path) 'console-host-common.ps1')
if (-not $Source) { $Source = Split-Path -Parent $MyInvocation.MyCommand.Path }

Assert-64Bit
if (-not $CheckOnly) { Assert-Elevated }
$exeSource = Join-Path $Source $ExeName
if (-not (Test-Path -LiteralPath $exeSource)) { throw "Not found: $exeSource" }
# Every blocker is collected, so -CheckOnly lists them all at once.
$problems = @()
if (Get-Service -Name $LegacyServiceName -ErrorAction SilentlyContinue) {
  $problems += "The test build ($LegacyServiceName) is still installed. Remove it first with packaging\windows\spike\uninstall.ps1."
}
if (Get-Service -Name $ServiceName -ErrorAction SilentlyContinue) { $problems += "Service $ServiceName already exists. Use update.ps1, or uninstall.ps1 first." }
foreach ($d in @($ProgramDir, $DataDir)) {
  if (Test-Path -LiteralPath $d) { $problems += "$d already exists. Run uninstall.ps1 first." }
}
if (Get-NetFirewallRule -Name $RuleName -ErrorAction SilentlyContinue) { $problems += "Firewall rule $RuleName already exists. Run uninstall.ps1 first." }
if (-not (Get-NetAdapter -Name 'Tailscale' -ErrorAction SilentlyContinue)) { $problems += 'No network adapter named Tailscale.' }

$mode = if ($Real) { 'real' } else { 'test' }
$startMode = if ($Real) { 'Automatic' } else { 'Manual' }
$exeHash = (Get-FileHash -LiteralPath $exeSource -Algorithm SHA256).Hash.ToLowerInvariant()
$sasNow = Get-SasPolicy

if ($problems.Count -gt 0 -and -not $CheckOnly) { throw ($problems -join "`n") }
if ($CheckOnly) {
  if ($problems.Count -gt 0) {
    Write-Host 'Check only: NOT ready. Nothing was changed.'
    $problems | ForEach-Object { Write-Host "  BLOCKER: $_" }
  } else {
    Write-Host 'Check only: every check passed. Nothing was changed.'
  }
  Write-Host ("  exe:      {0}" -f $exeSource)
  Write-Host ("  SHA-256:  {0}" -f $exeHash)
  Write-Host ("  mode:     {0}{1}" -f $mode, $(if ($Real) { '' } else { " (expires after $ExpiryHours h)" }))
  Write-Host ("  would create {0} and {1}" -f $DataDir, $ProgramDir)
  Write-Host ("  would create service {0} ({1}{2}), firewall rule {3}" -f $ServiceName, $startMode, $(if ($Real) { ' + Recovery' } else { '' }), $RuleName)
  Write-Host ("  relay through PPM: {0}" -f $Relay)
  Write-Host ("  SoftwareSASGeneration now: {0}{1}" -f (Format-SasPolicy $sasNow), $(if ($Sas) { ' (would set 1)' } else { ' (left alone)' }))
  Write-Host ("  Tailscale IPv4: {0}" -f $(if ($ip = Get-TailscaleIPv4) { $ip } else { '(none)' }))
  if ($problems.Count -gt 0) { exit 1 }
  exit 0
}

$state = [ordered]@{
  version      = 2
  installedAt  = (Get-Date).ToUniversalTime().ToString('o')
  mode         = $mode
  programDir   = $ProgramDir
  dataDir      = $DataDir
  service      = $null
  startMode    = $null
  recovery     = $false
  firewallRule = $null
  sasPolicy    = $null
  exeSha256    = $null
  expiresAt    = $null
}
function Save-Record { $state | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $Record -Encoding UTF8 }

# 1. Data folder, SYSTEM and Administrators only from its first moment, before anything is written.
New-AdminOnlyDirectory $DataDir
Save-Record

$now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
$config = [ordered]@{
  version     = 1
  mode        = $mode
  relay       = ($Relay -eq 'on')
  port        = $Port
  installedAt = $now
  capture     = 'gdi'
}
if (-not $Real) {
  $config.expiresAt = $now + [int64]($ExpiryHours * 3600)
  $state.expiresAt = $config.expiresAt
}
$config | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $DataDir 'config.json') -Encoding UTF8

# 2. Program folder and exe.
New-Item -ItemType Directory -Path $ProgramDir | Out-Null
Set-AdminOnlyAcl $ProgramDir
Copy-Item -LiteralPath $exeSource -Destination $ExePath
Grant-UsersRunExe
$installed = (Get-FileHash -LiteralPath $ExePath -Algorithm SHA256).Hash.ToLowerInvariant()
if ($installed -ne $exeHash) { throw 'The copied exe does not match its source; run uninstall.ps1.' }
$state.exeSha256 = $exeHash
Save-Record

# 3. Service.
$state.service = $ServiceName
$state.startMode = $startMode
Save-Record
New-Service -Name $ServiceName -BinaryPathName "`"$ExePath`" service" -DisplayName 'PPM Console Host' `
  -Description 'Lets your own devices see and use this PC through PPM, sign-in and UAC screens included. Stop it any time with "ppm-console-host.exe off".' `
  -StartupType $startMode | Out-Null
if ($Real) {
  $state.recovery = $true
  Save-Record
  Set-ServiceRecovery
}

# 4. Firewall: port 8444, Tailscale interface only, this exe only.
$state.firewallRule = $RuleName
Save-Record
New-NetFirewallRule -Name $RuleName -DisplayName 'PPM Console Host (Tailscale 8444)' -Direction Inbound `
  -Protocol TCP -LocalPort $Port -InterfaceAlias 'Tailscale' -Program $ExePath -Action Allow -Profile Any | Out-Null

# 5. Ctrl+Alt+Del from a service, only when asked. The previous value is recorded first.
if ($Sas) {
  $state.sasPolicy = [ordered]@{ existed = $sasNow.existed; previous = $sasNow.value }
  Save-Record
  Set-ItemProperty -Path $PolicyKey -Name 'SoftwareSASGeneration' -Value 1 -Type DWord
}

# Start, then show the enrollment codes on a screen of their own.
$health = $null
$requirePort = [bool](Get-TailscaleIPv4)
if (-not $NoStart) {
  try { Start-Service -Name $ServiceName } catch { Write-Host "Start failed: $($_.Exception.Message)" }
  $health = Wait-Healthy -Seconds 120 -RequirePort $requirePort
}

if ($health -and $health.healthy) {
  $enrollPaths = @('direct') + $(if ($Relay -eq 'on') { @('relay') } else { @() })
  Show-EnrollCodes -Paths $enrollPaths
}

Write-Host ''
Write-Host ("Installed PPM Console Host ({0} install)." -f $mode)
if (-not $Real) { Write-Host ("Expires: {0} (local time)" -f ([DateTimeOffset]::FromUnixTimeSeconds($config.expiresAt).LocalDateTime)) }
Write-Host ("exe SHA-256: {0}" -f $exeHash)
Write-Host ("Service: {0}, start type {1}{2}" -f (Get-Service -Name $ServiceName).Status, $startMode, $(if ($Real) { ' + Recovery' } else { '' }))
if ($health) {
  Write-Host ("Health: {0} (control pipe answers: {1}, port {2} on Tailscale answers: {3})" -f (Format-Health $health $requirePort), $health.control, $Port, $health.port)
}
Write-Host ("SoftwareSASGeneration: {0}" -f (Format-SasPolicy (Get-SasPolicy)))
Write-Host ''
Show-Commands
if ($health -and -not $health.healthy) {
  Write-Host ''
  Write-Host ('NOT HEALTHY: ' + (Format-Health $health $requirePort) + '. Log: ' + (Join-Path $DataDir 'logs\service.log'))
  exit 1
}
exit 0
