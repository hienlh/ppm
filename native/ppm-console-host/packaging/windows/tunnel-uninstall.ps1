<#
.SYNOPSIS
  Removes the tunnel door's pieces and checks that nothing is left. Run from an elevated 64-bit
  PowerShell. PPM Console Host itself stays installed (uninstall.ps1 removes everything).

.DESCRIPTION
  Works from the fixed names, so a half-finished tunnel-install.ps1 is removed too. Steps:
    1. close the door in the core (clear-tunnel through the admin pipe), if the core is running
    2. stop the tunnel service and end any process still running this install's cloudflared (by
       exact path), then delete the service
    3. delete the four firewall rules
    4. delete C:\Program Files\PPM Console Host\cloudflared, C:\ProgramData\PPM Console Host\tunnel
       (the settings and credentials), tunnel-log and tunnel-record.json
  Then checks each one and prints PASS or FAIL. Exit code 0 only when everything passed.
  -CheckOnly lists what is installed (no administrator needed) and changes nothing.
#>
[CmdletBinding()]
param([switch]$CheckOnly)
$ErrorActionPreference = 'Continue'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
. (Join-Path $here 'console-host-common.ps1')
. (Join-Path $here 'tunnel-common.ps1')

Assert-64Bit
if ($CheckOnly) {
  $svc = Get-Service -Name $TunnelServiceName -ErrorAction SilentlyContinue
  Write-Host 'Check only: nothing will be changed.'
  Write-Host ("  service {0}: {1}" -f $TunnelServiceName, $(if ($svc) { "$($svc.Status), $($svc.StartType)" } else { 'absent' }))
  Write-Host ("  firewall rules: {0}" -f $(if (($r = Get-TunnelRulesPresent).Count) { $r -join ', ' } else { 'none' }))
  foreach ($d in @($CloudflaredDir, $TunnelDataDir, $TunnelLogDir)) { Write-Host ("  folder {0}: {1}" -f $d, (Test-Path -LiteralPath $d)) }
  exit 0
}
Assert-Elevated

# Each folder is removed only if it is what the installer or the core made: a link is removed as a
# link (never what it points to), and nothing under a folder someone else owns is followed.
function Remove-OwnedFolder([string]$Path) {
  $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
  if (-not $item) { return }
  if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { [IO.Directory]::Delete($Path, $false); return }
  Remove-Item -LiteralPath $Path -Recurse -Force
}

# 1. Close the door in the core first, so it stops listening and forgets the credentials.
$coreClosed = $true
if ((Get-Service -Name $ServiceName -ErrorAction SilentlyContinue).Status -eq 'Running') {
  try {
    $reply = Send-AdminRequest '{"cmd":"clear-tunnel"}'
    $coreClosed = [bool]$reply.ok
    if (-not $reply.ok) { Write-Host "The core did not close the door: $($reply.error)" }
  } catch {
    $coreClosed = $false
    Write-Host "Could not reach the core's admin pipe: $($_.Exception.Message)"
  }
}

# 2. The service.
if (Get-Service -Name $TunnelServiceName -ErrorAction SilentlyContinue) {
  Stop-Service -Name $TunnelServiceName -Force -ErrorAction SilentlyContinue
  Stop-TunnelProcesses
  & sc.exe delete $TunnelServiceName | Out-Null
  for ($i = 0; $i -lt 20 -and (Get-Service -Name $TunnelServiceName -ErrorAction SilentlyContinue); $i++) { Start-Sleep -Milliseconds 250 }
}
Stop-TunnelProcesses

# 3. Firewall rules.
Remove-TunnelRules

# 4. Folders and the record. The data folders are only touched inside a trusted product folder.
Remove-OwnedFolder $CloudflaredDir
if (Test-TrustedFolder $DataDir) {
  Remove-OwnedFolder $TunnelDataDir
  Remove-OwnedFolder $TunnelLogDir
  Remove-Item -LiteralPath $TunnelRecord -Force -ErrorAction SilentlyContinue
} elseif (Test-Path -LiteralPath $DataDir) {
  Write-Host "$DataDir was not made by the installer: nothing in it is touched."
}

# Self-check.
$results = [ordered]@{}
$results['door closed in the core (or the core is not running)'] = $coreClosed
$results['tunnel service gone'] = -not (Get-Service -Name $TunnelServiceName -ErrorAction SilentlyContinue)
$results['no cloudflared of this install running'] = -not (Get-CimInstance Win32_Process -Filter "Name = 'cloudflared.exe'" -ErrorAction SilentlyContinue | Where-Object { $_.ExecutablePath -ieq $CloudflaredExe })
$results['firewall rules gone'] = ((Get-TunnelRulesPresent).Count -eq 0)
$results['cloudflared folder gone'] = -not (Test-Path -LiteralPath $CloudflaredDir)
$results['tunnel settings and credentials gone'] = -not (Test-Path -LiteralPath $TunnelDataDir)
$results['tunnel log folder gone'] = -not (Test-Path -LiteralPath $TunnelLogDir)
$failed = 0
foreach ($k in $results.Keys) {
  $ok = [bool]$results[$k]
  if (-not $ok) { $failed++ }
  Write-Host ("{0}  {1}" -f $(if ($ok) { 'PASS' } else { 'FAIL' }), $k)
}
if ($failed -gt 0) { exit 1 }
Write-Host 'Tunnel door removed cleanly.'
exit 0
