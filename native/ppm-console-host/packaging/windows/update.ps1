<#
.SYNOPSIS
  Replaces the installed ppm-console-host.exe with a new build, and puts the old one back by
  itself if the new one does not come up. Run from an elevated 64-bit PowerShell.

.DESCRIPTION
  1. Checks the new exe's SHA-256 against -Sha256 (the hash printed on the card), and that a test
     install has not expired, before touching anything.
  2. Holds off Windows' restart-after-failure for the length of the update, stops the service and
     ends its processes (by exact path).
  3. Keeps the running exe as ppm-console-host.exe.prev (replacing an older .prev), copies the
     new one in, and checks the copy's hash.
  4. Starts the service and waits up to -WaitSeconds (120) for it to run, answer on its control
     pipe and, if port 8444 on the Tailscale address answered before the update, answer there too,
     and stay that way for 10 s.
  5. If any step after the swap fails: stops it, keeps the failed build as .failed, puts .prev back
     and starts it again (exit code 1). Restart-after-failure is restored in every case.
  A service that was stopped before the update is stopped again afterwards. Configuration,
  passkeys and logs in C:\ProgramData\PPM Console Host are not touched.

  -CheckOnly runs every read-only check (no administrator needed) and changes nothing.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File .\update.ps1 -Source .\dist -Sha256 <hash from the card>
#>
[CmdletBinding()]
param(
  [string]$Source,
  [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{64}$')][string]$Sha256,
  [ValidateRange(10, 600)][int]$WaitSeconds = 120,
  [switch]$CheckOnly
)
$ErrorActionPreference = 'Stop'
. (Join-Path (Split-Path -Parent $MyInvocation.MyCommand.Path) 'console-host-common.ps1')
if (-not $Source) { $Source = Split-Path -Parent $MyInvocation.MyCommand.Path }

Assert-64Bit
if (-not $CheckOnly) { Assert-Elevated }
$newExe = Join-Path $Source $ExeName
if (-not (Test-Path -LiteralPath $newExe)) { throw "Not found: $newExe" }
if (-not (Get-Service -Name $ServiceName -ErrorAction SilentlyContinue)) { throw "Service $ServiceName is not installed; use install.ps1." }
if (-not (Test-Path -LiteralPath $ExePath)) {
  $hasPrev = Test-Path -LiteralPath $PrevExePath
  if ($CheckOnly) {
    Write-Host ("Check only: {0} is missing{1}. Nothing was changed." -f $ExePath, $(if ($hasPrev) { '; run without -CheckOnly to put .prev back' } else { '' }))
    exit 1
  }
  # An update cut short between the two moves: put the previous build back rather than reinstalling
  # (which would delete the passkeys).
  if (-not $hasPrev) { throw "$ExePath is missing and there is no .prev; uninstall.ps1, then install.ps1." }
  Move-Item -LiteralPath $PrevExePath -Destination $ExePath
  Grant-UsersRunExe
  throw "$ExePath was missing; the previous build was put back from .prev. Start-Service $ServiceName, then run the update again."
}
$expected = $Sha256.ToLowerInvariant()
$newHash = (Get-FileHash -LiteralPath $newExe -Algorithm SHA256).Hash.ToLowerInvariant()
if ($newHash -ne $expected) { throw "SHA-256 of $newExe is $newHash, not the $expected on the card. Nothing was changed." }
$oldHash = (Get-FileHash -LiteralPath $ExePath -Algorithm SHA256).Hash.ToLowerInvariant()
if ($newHash -eq $oldHash) { throw 'That build is already installed. Nothing was changed.' }

# A test install past its expiry refuses to start whatever the build: every update would "fail".
$configFile = Join-Path $DataDir 'config.json'
if (Test-Path -LiteralPath $configFile) {
  try { $cfg = Get-Content -LiteralPath $configFile -Raw | ConvertFrom-Json } catch { $cfg = $null }
  if ($cfg -and $cfg.mode -ne 'real' -and $cfg.expiresAt -and ([DateTimeOffset]::UtcNow.ToUnixTimeSeconds() -ge [int64]$cfg.expiresAt)) {
    throw 'This test install has expired; no build would start. uninstall.ps1, then install.ps1. Nothing was changed.'
  }
}

$wasRunning = ((Get-Service -Name $ServiceName).Status -eq 'Running')
$tailscaleIp = Get-TailscaleIPv4
# Port 8444 counts only if it answered before: a Tailscale or certificate problem that predates the
# update must not roll back a good build.
$portWasUp = $wasRunning -and (Test-Port $tailscaleIp $Port)
$requirePort = [bool]$tailscaleIp -and ($portWasUp -or -not $wasRunning)
$recovery = Test-ServiceRecovery

if ($CheckOnly) {
  Write-Host 'Check only: every check passed. Nothing was changed.'
  Write-Host ("  installed: {0}" -f $oldHash)
  Write-Host ("  new:       {0} (matches the card)" -f $newHash)
  Write-Host ("  service running now: {0}; port {1} answers now: {2}; will require the port after: {3}" -f $wasRunning, $Port, $portWasUp, $requirePort)
  Write-Host ("  restart-after-failure set: {0} (held off during the update)" -f $recovery)
  Write-Host ("  would keep the installed exe as {0} and wait up to {1} s for the new one" -f $PrevExePath, $WaitSeconds)
  exit 0
}

function Update-Record([hashtable]$Changes) {
  if (-not (Test-Path -LiteralPath $Record) -or -not (Test-TrustedFolder $DataDir)) { return }
  try {
    $r = Get-Content -LiteralPath $Record -Raw | ConvertFrom-Json
    foreach ($k in $Changes.Keys) { $r | Add-Member -NotePropertyName $k -NotePropertyValue $Changes[$k] -Force }
    $r | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $Record -Encoding UTF8
  } catch { Write-Host "Could not update install-record.json: $($_.Exception.Message)" }
}

# A process that just ended can hold its exe for a moment; a rollback must not give up on that.
function Move-WithRetry([string]$From, [string]$To) {
  for ($i = 1; $i -le 10; $i++) {
    try { Move-Item -LiteralPath $From -Destination $To -Force -ErrorAction Stop; return } catch {
      if ($i -eq 10) { throw "Could not move $From to ${To}: $($_.Exception.Message). Put it back by hand, then Start-Service $ServiceName." }
      Start-Sleep -Milliseconds 500
    }
  }
}

Update-Record @{ updatingTo = $newHash; previousSha256 = $oldHash }
$swapped = $false
$updated = $false
$health = $null
$back = $null
try {
  if ($recovery) { Suspend-ServiceRecovery }
  if (-not (Stop-ConsoleHost)) { throw 'the service would not stop and its process is still running' }
  if (Test-Path -LiteralPath $PrevExePath) { Remove-Item -LiteralPath $PrevExePath -Force }
  Move-WithRetry $ExePath $PrevExePath
  $swapped = $true
  Copy-Item -LiteralPath $newExe -Destination $ExePath -Force
  Grant-UsersRunExe
  $copied = (Get-FileHash -LiteralPath $ExePath -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($copied -ne $newHash) { throw 'the copied exe does not match the card' }
  try { Start-Service -Name $ServiceName } catch { Write-Host "Start failed: $($_.Exception.Message)" }
  $health = Wait-Healthy -Seconds $WaitSeconds -RequirePort $requirePort
  if (-not $health.healthy) { throw ('the new build did not come up within {0} s: {1}' -f $WaitSeconds, (Format-Health $health $requirePort)) }
  $updated = $true
} catch {
  Write-Host ("Update failed: {0}" -f $_.Exception.Message)
  if ($swapped) {
    Write-Host 'Putting the previous build back.'
    [void](Stop-ConsoleHost)
    $failed = "$ExePath.failed"
    if (Test-Path -LiteralPath $ExePath) {
      if (Test-Path -LiteralPath $failed) { Remove-Item -LiteralPath $failed -Force }
      Move-WithRetry $ExePath $failed
    }
    Move-WithRetry $PrevExePath $ExePath
    Grant-UsersRunExe
  }
  if ($wasRunning -or $swapped) {
    try { Start-Service -Name $ServiceName } catch { Write-Host "Start failed: $($_.Exception.Message)" }
    $back = Wait-Healthy -Seconds $WaitSeconds -RequirePort $requirePort
  }
} finally {
  if ($recovery) {
    try { Set-ServiceRecovery } catch { Write-Host "Could not restore restart-after-failure: $($_.Exception.Message). It stays off until set again (Set-ServiceRecovery in console-host-common.ps1)." }
  }
}

if ($updated) {
  Update-Record @{ exeSha256 = $newHash; updatedAt = (Get-Date).ToUniversalTime().ToString('o'); updatingTo = $null }
  Write-Host ("Updated. Running {0}, version {1}." -f $newHash, $health.version)
  Write-Host ("The previous build is kept as {0}." -f $PrevExePath)
  if (-not $wasRunning) {
    [void](Stop-ConsoleHost)
    Write-Host 'The service was stopped before the update, so it is stopped again.'
  }
  exit 0
}

Update-Record @{ updatingTo = $null; lastFailedUpdate = $newHash }
$now = (Get-FileHash -LiteralPath $ExePath -Algorithm SHA256 -ErrorAction SilentlyContinue).Hash
$now = if ($now) { $now.ToLowerInvariant() } else { '(missing)' }
Write-Host ("Installed now: {0} ({1})." -f $now, $(if ($now -eq $oldHash) { 'the previous build' } else { 'NOT the previous build' }))
if ($back) { Write-Host ("Previous build: {0}." -f (Format-Health $back $requirePort)) }
if ($swapped) { Write-Host ("The failed build is kept as {0}.failed; the log is in {1}." -f $ExePath, (Join-Path $DataDir 'logs')) }
exit 1
