<#
.SYNOPSIS
  Sets up the tunnel door (or removes it with -Clear). Run from an elevated 64-bit PowerShell after
  tunnel-install.ps1.

.DESCRIPTION
  Security design D19.0, D19.2, D19.4. Hands the hostname, the tunnel id, PPM's origins and the
  tunnel's credentials file to the core through its admin pipe; the core checks them, writes them
  into C:\ProgramData\PPM Console Host\tunnel\ with their own DACL and opens the door. Then the
  tunnel service is set to start with Windows and (re)started.

  By default the door acts with the signed-in user's rights, like the relay through PPM: it sees
  every screen but cannot click the sign-in or lock screen, UAC, admin windows or press
  Ctrl+Alt+Del. -Full gives it full rights, as on Tailscale, and is refused while this machine holds
  anything that controls a Cloudflare account (cert.pem, cert.pem.bak-*, TUNNEL_ORIGIN_CERT): with
  full rights, whoever controls the Cloudflare account holding the tunnel controls this machine.

  The credentials file is removed from where it was once the core holds its copy: a copy left in a
  user folder counts as known to that user.

  -Clear closes the door: the core removes its settings, the tunnel service stops and goes back to
  starting by hand. -CheckOnly checks everything it can without the admin pipe and changes nothing.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File .\set-tunnel.ps1 -Hostname console.example.com -TunnelId <uuid> -Credentials C:\Users\me\.cloudflared\<uuid>.json -PpmOrigin https://ppm.example.com
#>
[CmdletBinding()]
param(
  [string]$Hostname,
  [string]$TunnelId,
  # cloudflared's credentials file for that tunnel (<tunnel id>.json).
  [string]$Credentials,
  # PPM's own origins, the only pages that may frame the door's viewer. None: no framing at all.
  [string[]]$PpmOrigin = @(),
  [switch]$Full,
  [switch]$Clear,
  [switch]$CheckOnly
)
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
. (Join-Path $here 'console-host-common.ps1')
. (Join-Path $here 'tunnel-common.ps1')

Assert-64Bit
if (-not $CheckOnly) { Assert-Elevated }
$problems = @()
if (-not (Get-Service -Name $ServiceName -ErrorAction SilentlyContinue)) { $problems += "PPM Console Host is not installed (no service $ServiceName)." }
if (-not (Get-Service -Name $TunnelServiceName -ErrorAction SilentlyContinue)) { $problems += "The tunnel pieces are not installed (no service $TunnelServiceName). Run tunnel-install.ps1 first." }
$certs = @(Find-OriginCerts)

if (-not $Clear) {
  if (-not $Hostname) { $problems += '-Hostname is required.' }
  elseif ($Hostname -notmatch '^(?=.{1,253}$)([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$') { $problems += "-Hostname $Hostname is not a lowercase DNS name." }
  elseif ($Hostname -like '*.ts.net' -or $Hostname -like '*.trycloudflare.com') { $problems += "-Hostname: $Hostname cannot be the tunnel door (Tailscale names are the direct door; quick tunnel names change on every start)." }
  if ($TunnelId -notmatch '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$') { $problems += '-TunnelId must be the tunnel''s lowercase UUID.' }
  foreach ($o in $PpmOrigin) { if ($o -notmatch '^https://[^/\s]+$') { $problems += "-PpmOrigin $o must be https://host[:port] with nothing after it." } }
  $credText = $null
  if (-not $Credentials -or -not (Test-Path -LiteralPath $Credentials -PathType Leaf)) {
    $problems += '-Credentials must name the tunnel''s credentials file.'
  } else {
    $credText = [IO.File]::ReadAllText((Resolve-Path -LiteralPath $Credentials).Path)
    try { $cred = $credText | ConvertFrom-Json } catch { $cred = $null }
    # Only the tunnel id is looked at here; nothing from the file is ever printed.
    if (-not $cred -or -not $cred.TunnelID) { $problems += 'The credentials file is not cloudflared''s tunnel credentials.' }
    elseif ($cred.TunnelID -ne $TunnelId) { $problems += 'The credentials file belongs to another tunnel.' }
  }
  if ($Full -and $certs.Count -gt 0) {
    $problems += 'Full rights refused: this machine holds what controls a Cloudflare account (listed below). Remove them, or set the door up without -Full.'
  }
}

if ($Full -and -not $Clear) {
  Write-Host 'Full rights for the tunnel door. Whoever controls the Cloudflare account holding this tunnel controls this machine:'
  Write-Host '  - the zone and tunnel must live on a Cloudflare account kept for this alone;'
  Write-Host '  - no API token for that account on this machine, and never sign in to its dashboard on this machine;'
  Write-Host '  - create the tunnel with a one-off login, then revoke that login''s token in the dashboard (deleting cert.pem does not revoke it);'
  Write-Host '  - recommended: Cloudflare Access in front of the hostname.'
}
if ($certs.Count -gt 0 -and -not $Clear) {
  Write-Host 'Found on this machine (a detection only: a signed-in dashboard or a token kept elsewhere cannot be seen from here):'
  $certs | ForEach-Object { Write-Host "  $_" }
}

if ($problems.Count -gt 0 -and -not $CheckOnly) { throw ($problems -join "`n") }
if ($CheckOnly) {
  if ($problems.Count -gt 0) {
    Write-Host 'Check only: NOT ready. Nothing was changed.'
    $problems | ForEach-Object { Write-Host "  BLOCKER: $_" }
  } else {
    Write-Host 'Check only: every check passed. Nothing was changed.'
  }
  if ($Clear) { Write-Host '  would close the tunnel door, stop the tunnel service and set it back to Manual' }
  else {
    Write-Host ("  would set up {0} with {1}" -f $Hostname, $(if ($Full) { 'full rights' } else { 'the signed-in user''s rights' }))
    Write-Host ("  PPM origins allowed to frame it: {0}" -f $(if ($PpmOrigin.Count) { $PpmOrigin -join ', ' } else { '(none)' }))
    Write-Host '  would remove the credentials file from where it is once the core holds its copy'
  }
  if ($problems.Count -gt 0) { exit 1 }
  exit 0
}

if ($Clear) {
  $reply = Send-AdminRequest '{"cmd":"clear-tunnel"}'
  if (-not $reply.ok) { throw "The core refused: $($reply.error)" }
  Write-Host ("Open tunnel session ended: {0}. Tunnel passkeys removed: {1}." -f $reply.endedSession, $reply.removedPasskeys)
  Stop-Service -Name $TunnelServiceName -ErrorAction SilentlyContinue
  Stop-TunnelProcesses
  # Back to starting by hand: with no door there is nothing for it to carry.
  Set-Service -Name $TunnelServiceName -StartupType Manual
  Write-Host 'Tunnel door closed. The tunnel service is stopped and starts by hand only.'
  exit 0
}

$request = [ordered]@{ cmd = 'set-tunnel'; hostname = $Hostname; tunnelId = $TunnelId; ppmOrigins = @($PpmOrigin); full = [bool]$Full; credentials = $credText }
$reply = Send-AdminRequest ($request | ConvertTo-Json -Compress)
$credText = $null
$request = $null
if (-not $reply.ok) { throw "The core refused: $($reply.error)" }
if ($reply.endedSession) { Write-Host 'The open tunnel session was ended: it was granted under the old setting.' }
if ($reply.removedPasskeys -gt 0) { Write-Host ("{0} passkey(s) of the old hostname were removed; enroll again with a tunnel code." -f $reply.removedPasskeys) }

# The core holds its own copy now; a copy left in a user folder counts as known to that user.
try {
  Remove-Item -LiteralPath $Credentials -Force
  Write-Host "Removed $Credentials (the core keeps its own copy, readable by SYSTEM, Administrators and the tunnel service only)."
} catch {
  Write-Host "Could not remove ${Credentials}: $($_.Exception.Message). Delete it by hand: anyone who reads it can serve a page on this hostname."
}

# The door's service starts with Windows while a door is set up.
Set-Service -Name $TunnelServiceName -StartupType Automatic
Stop-Service -Name $TunnelServiceName -ErrorAction SilentlyContinue
Stop-TunnelProcesses
Start-Service -Name $TunnelServiceName
Start-Sleep -Seconds 3
$svc = Get-Service -Name $TunnelServiceName
Write-Host ("Tunnel door set up: https://{0}/ with {1}. Tunnel service: {2}." -f $reply.hostname, $(if ($reply.full) { 'full rights' } else { 'the signed-in user''s rights' }), $svc.Status)
Write-Host 'Check it from the phone: the page opens and asks for a tunnel enrollment code (ppm-console-host.exe enroll-code tunnel).'
exit 0
