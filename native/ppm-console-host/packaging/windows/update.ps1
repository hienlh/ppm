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
  A service that was stopped before the update is stopped again afterwards. Passkeys and logs in
  C:\ProgramData\PPM Console Host are not touched; config.json only by -Codec and -Relay.

  -Codec h264|jpeg switches the codec, with a new build or (no -Sha256) on the installed one: jpeg
  never opens an H.264 encoder, the way to a picture if the encoder misbehaves.
  -Relay on|off turns the path through PPM on or off on the installed build (not with -Sha256),
  without reinstalling: passkeys stay; with it off, the relay refuses every viewer and PPM cannot
  open a session. The service restarts, so an open session ends.
  -CheckOnly runs every read-only check (no administrator needed) and changes nothing.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File .\update.ps1 -Source .\dist -Sha256 <hash from the card>
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File .\update.ps1 -Codec jpeg
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File .\update.ps1 -Relay off
#>
[CmdletBinding()]
param(
  [string]$Source,
  [ValidatePattern('^[0-9a-fA-F]{64}$')][string]$Sha256,
  [ValidateSet('h264', 'jpeg')][string]$Codec,
  [ValidateSet('on', 'off')][string]$Relay,
  [ValidateRange(10, 600)][int]$WaitSeconds = 120,
  [switch]$CheckOnly
)
$ErrorActionPreference = 'Stop'
. (Join-Path (Split-Path -Parent $MyInvocation.MyCommand.Path) 'console-host-common.ps1')
if (-not $Source) { $Source = Split-Path -Parent $MyInvocation.MyCommand.Path }
if (-not $Sha256 -and -not $Codec -and -not $Relay) { throw 'Give -Source and -Sha256 for a new build, -Codec h264|jpeg to switch the codec, -Relay on|off for the path through PPM.' }
if ($Sha256 -and $Relay) { throw '-Relay changes the installed build only: run it on its own, before or after the update. Nothing was changed.' }

Assert-64Bit
if (-not $CheckOnly) { Assert-Elevated }
if (-not (Get-Service -Name $ServiceName -ErrorAction SilentlyContinue)) { throw "Service $ServiceName is not installed; use install.ps1." }
$configFile = Join-Path $DataDir 'config.json'
# Only an admin run writes anything here; a read-only check by a normal user cannot read the folders at all.
if (-not $CheckOnly) {
  if (-not (Test-TrustedFolder $DataDir)) { throw "$DataDir was not made by the installer; nothing in it is used." }
  if (-not (Test-TrustedFolder $ProgramDir)) { throw "$ProgramDir is not the installer's (wrong owner, writable by others, or a link). Nothing was changed." }
  if (-not (Test-ServiceImagePath)) { throw "Service $ServiceName does not run $ServiceImagePath; it was changed outside these scripts. Nothing was changed." }
}

function Read-Config { Get-Content -LiteralPath $configFile -Raw | ConvertFrom-Json }
function Write-ConfigCodec([string]$Value) { Set-ConfigValue $configFile 'codec' $Value }
$prevCodec = $(try { $c0 = Read-Config; if ($c0.codec) { [string]$c0.codec } else { 'h264' } } catch { 'h264' })
# The relay is on unless config.json says false (as the service reads it).
$prevRelay = $(try { $c0 = Read-Config; if ($c0.relay -eq $false) { 'off' } else { 'on' } } catch { 'on' })

# Settings only, on the installed build (codec, relay): write them, restart if running, check it
# comes back.
if (-not $Sha256) {
  $running = ((Get-Service -Name $ServiceName).Status -eq 'Running')
  $changeCodec = $Codec -and $Codec -ne $prevCodec
  $changeRelay = $Relay -and $Relay -ne $prevRelay
  if ($CheckOnly) {
    Write-Host 'Check only: nothing was changed.'
    if ($Codec) { Write-Host ("  codec now: {0}; would set {1}" -f $prevCodec, $Codec) }
    if ($Relay) { Write-Host ("  relay through PPM now: {0}; would set {1}" -f $prevRelay, $Relay) }
    Write-Host ("  service running: {0} (would restart)" -f $running)
    exit 0
  }
  if (-not $changeCodec -and -not $changeRelay) { Write-Host 'Already set that way. Nothing was changed.'; exit 0 }
  if ($changeCodec) { Write-ConfigCodec $Codec }
  if ($changeRelay) { Set-ConfigValue $configFile 'relay' ($Relay -eq 'on') }
  if (Test-Path -LiteralPath $Record) {
    try {
      $r = Get-Content -LiteralPath $Record -Raw | ConvertFrom-Json
      if ($changeCodec) { $r | Add-Member -NotePropertyName codec -NotePropertyValue $Codec -Force }
      if ($changeRelay) { $r | Add-Member -NotePropertyName relay -NotePropertyValue ($Relay -eq 'on') -Force }
      $r | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $Record -Encoding UTF8
    } catch { Write-Host "Could not update install-record.json: $($_.Exception.Message)" }
  }
  if ($changeCodec) { Write-Host ("Codec: {0} -> {1}." -f $prevCodec, $Codec) }
  if ($changeRelay) { Write-Host ("Relay through PPM: {0} -> {1}." -f $prevRelay, $Relay) }
  if (-not $running) { Write-Host 'The service is stopped; the change applies at its next start.'; exit 0 }
  [void](Stop-ConsoleHost)
  try { Start-Service -Name $ServiceName } catch { Write-Host "Start failed: $($_.Exception.Message)" }
  $requirePortNow = [bool](Get-TailscaleIPv4)
  $h = Wait-Healthy -Seconds $WaitSeconds -RequirePort $requirePortNow
  Write-Host ("Restarted: {0}." -f (Format-Health $h $requirePortNow))
  if ($h.healthy) { exit 0 } else { exit 1 }
}
$newExe = Join-Path $Source $ExeName
if (-not (Test-Path -LiteralPath $newExe)) { throw "Not found: $newExe" }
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
  if ($Codec) { Write-Host ("  codec: {0} -> {1}" -f $prevCodec, $Codec) }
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
  if ($Codec -and $Codec -ne $prevCodec) { Write-ConfigCodec $Codec }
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
  if ($Codec -and $Codec -ne $prevCodec) {
    try { Write-ConfigCodec $prevCodec } catch { Write-Host "Could not put the codec back to ${prevCodec}: $($_.Exception.Message)" }
  }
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
  Update-Record @{ exeSha256 = $newHash; updatedAt = (Get-Date).ToUniversalTime().ToString('o'); updatingTo = $null; codec = $(if ($Codec) { $Codec } else { $prevCodec }) }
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
