<#
.SYNOPSIS
  Adds the tunnel door's pieces to an installed PPM Console Host. Run from an elevated 64-bit
  PowerShell. Opens nothing by itself: set-tunnel.ps1 sets the door up afterwards.

.DESCRIPTION
  Security design D19.2. Needs PPM Console Host installed (install.ps1). Changes exactly these
  things, each written to tunnel-record.json before it is made, so tunnel-uninstall.ps1 can undo a
  partial install too:
    1. C:\Program Files\PPM Console Host\cloudflared\cloudflared.exe: cloudflared 2026.3.0, checked
       against its pinned SHA-256 before and after the copy. Inside the admin-only program folder.
    2. C:\ProgramData\PPM Console Host\tunnel-log\: SYSTEM and Administrators full control, the tunnel
       service's SID allowed to write (cloudflared's log, nothing else). The settings folder tunnel\
       is made by the core itself on set-tunnel.
    3. service PPMConsoleHostTunnel: runs the pinned cloudflared with a fixed command line (no self
       update, no remote diagnostics, metrics on loopback), as LocalService, with its own SID in its
       token (sidtype unrestricted) so the core can tell it apart from every other LocalService.
       Manual until set-tunnel.ps1 sets the door up.
    4. four outbound block rules for that service's SID only, leaving it Cloudflare's edge (TCP/UDP
       7844), TCP 443, UDP 53 and the core's door on 127.0.0.1:8445: no LAN, no Tailscale range, no
       other loopback port, no other port.
  -CheckOnly runs every read-only check (no administrator needed) and changes nothing.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File .\tunnel-install.ps1 -Source .\dist
#>
[CmdletBinding()]
param(
  # A folder holding cloudflared.exe (2026.3.0, windows-amd64). Defaults to this script's folder,
  # resolved in the body: Windows PowerShell 5.1 leaves the script-root variable empty while it
  # evaluates parameter defaults.
  [string]$Source,
  [switch]$CheckOnly
)
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
. (Join-Path $here 'console-host-common.ps1')
. (Join-Path $here 'tunnel-common.ps1')
if (-not $Source) { $Source = $here }

Assert-64Bit
if (-not $CheckOnly) { Assert-Elevated }
$exeSource = Join-Path $Source 'cloudflared.exe'
# Every blocker is collected, so -CheckOnly lists them all at once.
$problems = @()
if (-not (Test-Path -LiteralPath $exeSource)) {
  $problems += "Not found: $exeSource (cloudflared $CloudflaredVersion, windows-amd64)."
  $sourceHash = '(none)'
} else {
  $sourceHash = (Get-FileHash -LiteralPath $exeSource -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($sourceHash -ne $CloudflaredSha256) { $problems += "$exeSource is not cloudflared $CloudflaredVersion (SHA-256 $sourceHash, expected $CloudflaredSha256)." }
}
if (-not (Get-Service -Name $ServiceName -ErrorAction SilentlyContinue)) { $problems += "PPM Console Host is not installed (no service $ServiceName). Run install.ps1 first." }
if (-not (Test-TrustedFolder $ProgramDir)) { $problems += "$ProgramDir is missing or was not made by the installer." }
if (-not (Test-TrustedFolder $DataDir)) { $problems += "$DataDir is missing or was not made by the installer." }
if (Get-Service -Name $TunnelServiceName -ErrorAction SilentlyContinue) { $problems += "Service $TunnelServiceName already exists. Run tunnel-uninstall.ps1 first." }
foreach ($d in @($CloudflaredDir, $TunnelLogDir)) {
  if (Test-Path -LiteralPath $d) { $problems += "$d already exists. Run tunnel-uninstall.ps1 first." }
}
$present = Get-TunnelRulesPresent
if ($present.Count -gt 0) { $problems += "Firewall rules already exist ($($present -join ', ')). Run tunnel-uninstall.ps1 first." }

if ($problems.Count -gt 0 -and -not $CheckOnly) { throw ($problems -join "`n") }
if ($CheckOnly) {
  if ($problems.Count -gt 0) {
    Write-Host 'Check only: NOT ready. Nothing was changed.'
    $problems | ForEach-Object { Write-Host "  BLOCKER: $_" }
  } else {
    Write-Host 'Check only: every check passed. Nothing was changed.'
  }
  Write-Host ("  cloudflared: {0}" -f $exeSource)
  Write-Host ("  SHA-256:     {0} (pinned {1})" -f $sourceHash, $CloudflaredSha256)
  Write-Host ("  would copy it to {0}" -f $CloudflaredExe)
  Write-Host ("  would create {0} (tunnel service may write)" -f $TunnelLogDir)
  Write-Host ("  would create service {0}: LocalService, sidtype unrestricted, Manual" -f $TunnelServiceName)
  Write-Host ("    command line: {0}" -f $TunnelImagePath)
  Write-Host ("    service SID:  {0}" -f $TunnelServiceSid)
  Write-Host ("  would create firewall rules: {0}" -f (($TunnelRules | ForEach-Object { $_.Name }) -join ', '))
  $certs = Find-OriginCerts
  if ($certs.Count -gt 0) { Write-Host ("  note: {0} Cloudflare account file(s) found; set-tunnel.ps1 -Full will refuse while they exist" -f $certs.Count) }
  if ($problems.Count -gt 0) { exit 1 }
  exit 0
}

$state = [ordered]@{
  version     = 1
  installedAt = (Get-Date).ToUniversalTime().ToString('o')
  cloudflared = $null
  logDir      = $null
  service     = $null
  rules       = @()
}
function Save-TunnelRecord { $state | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $TunnelRecord -Encoding UTF8 }

try {
  # 1. The pinned cloudflared, in the admin-only program folder (inherits its ACL).
  $state.cloudflared = $CloudflaredExe
  Save-TunnelRecord
  New-Item -ItemType Directory -Path $CloudflaredDir | Out-Null
  Copy-Item -LiteralPath $exeSource -Destination $CloudflaredExe
  $copied = (Get-FileHash -LiteralPath $CloudflaredExe -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($copied -ne $CloudflaredSha256) { throw "The copied cloudflared does not match the pinned SHA-256 ($copied)." }

  # 2. cloudflared's log folder: admin-only from its first moment, plus write for the tunnel SID.
  $state.logDir = $TunnelLogDir
  Save-TunnelRecord
  New-AdminOnlyDirectory $TunnelLogDir
  $acl = Get-Acl -LiteralPath $TunnelLogDir
  $sid = New-Object System.Security.Principal.SecurityIdentifier($TunnelServiceSid)
  $acl.AddAccessRule((New-Object System.Security.AccessControl.FileSystemAccessRule($sid, 'Modify', 'ContainerInherit,ObjectInherit', 'None', 'Allow')))
  Set-Acl -LiteralPath $TunnelLogDir -AclObject $acl

  # 3. The service: LocalService, its own SID in its token, Manual until the door is set up.
  $state.service = $TunnelServiceName
  Save-TunnelRecord
  # New-Service takes the command line as one string, quotes intact; handing it to sc.exe on a
  # command line would let Windows PowerShell 5.1 mangle the inner quotes around the paths.
  # LocalService has no password: an empty one is how a credential names it.
  $localService = New-Object System.Management.Automation.PSCredential('NT AUTHORITY\LocalService', (New-Object System.Security.SecureString))
  New-Service -Name $TunnelServiceName -BinaryPathName $TunnelImagePath -DisplayName 'PPM Console Host tunnel' -Description "Cloudflare tunnel for PPM Console Host's tunnel door (cloudflared $CloudflaredVersion)." -StartupType Manual -Credential $localService | Out-Null
  & sc.exe sidtype $TunnelServiceName unrestricted | Out-Null
  if ($LASTEXITCODE -ne 0) { throw "sc.exe sidtype $TunnelServiceName failed ($LASTEXITCODE)." }

  # 4. Firewall rules tied to that service's SID.
  $state.rules = @($TunnelRules | ForEach-Object { $_.Name })
  Save-TunnelRecord
  New-TunnelRules
} catch {
  Write-Host "Stopped: $($_.Exception.Message)"
  Write-Host 'Run tunnel-uninstall.ps1 to remove what was made; tunnel-record.json lists it.'
  exit 1
}

# Self-check.
$svc = Get-CimInstance Win32_Service -Filter "Name = '$TunnelServiceName'"
$results = [ordered]@{}
$results['cloudflared pinned copy'] = ((Get-FileHash -LiteralPath $CloudflaredExe -Algorithm SHA256).Hash.ToLowerInvariant() -eq $CloudflaredSha256)
$results['service runs as LocalService'] = ($svc -and $svc.StartName -eq 'NT AUTHORITY\LocalService')
$results['service command line fixed'] = ($svc -and $svc.PathName -eq $TunnelImagePath)
$results['service starts by hand only'] = ($svc -and $svc.StartMode -eq 'Manual')
$results['service SID in its token (unrestricted)'] = ((& sc.exe qsidtype $TunnelServiceName | Out-String) -match 'UNRESTRICTED')
$results['firewall rules present'] = ((Get-TunnelRulesPresent).Count -eq $TunnelRules.Count)
$failed = 0
foreach ($k in $results.Keys) {
  $ok = [bool]$results[$k]
  if (-not $ok) { $failed++ }
  Write-Host ("{0}  {1}" -f $(if ($ok) { 'PASS' } else { 'FAIL' }), $k)
}
if ($failed -gt 0) { exit 1 }
Write-Host ''
Write-Host 'Tunnel pieces installed. Nothing listens yet. Next, with the tunnel created on a Cloudflare'
Write-Host 'account kept for this alone (see set-tunnel.ps1):'
Write-Host '  powershell -ExecutionPolicy Bypass -File .\set-tunnel.ps1 -Hostname <name> -TunnelId <uuid> -Credentials <file> -PpmOrigin <https://...>'
exit 0
