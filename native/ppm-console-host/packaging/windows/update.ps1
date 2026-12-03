<#
.SYNOPSIS
  Replaces the installed ppm-console-host.exe with a new build, the viewer page with a new package,
  or both, and puts the old ones back by itself if the result does not come up. Run from an
  elevated 64-bit PowerShell.

.DESCRIPTION
  1. Checks the new exe's SHA-256 against -Sha256 (the hash printed on the card), a new viewer
     package (-Ui) against its own manifest, and that a test install has not expired, before
     touching anything.
  2. Holds off Windows' restart-after-failure for the length of the update, stops the service and
     ends its processes (by exact path).
  3. Keeps the running exe as ppm-console-host.exe.prev (replacing an older .prev), copies the
     new one in, and checks the copy's hash. With -Ui: copies the package to ui.new and checks it
     there first, keeps the installed ui\ as ui.prev, and moves ui.new into its place.
  4. Starts the service and waits up to -WaitSeconds (120) for it to run, answer on its control
     pipe and, if port 8444 on the Tailscale address answered before the update, answer there too,
     and stay that way for 10 s. With -Ui, it must also report the new package's version: the
     service checks ui\ against its manifest only when it starts, and serves no page if it fails.
  5. If any step after the swap fails: stops it, keeps the failed exe as .failed and the failed
     page as ui.failed, puts back both the previous exe and the previous ui\, and starts it again
     (exit code 1). Restart-after-failure is restored in every case.
  A service that was stopped before the update is stopped again afterwards. Passkeys and logs in
  C:\ProgramData\PPM Console Host are not touched; config.json only by -Codec and -Relay. The
  service keeps no hash of the viewer page anywhere: ui\ is checked against its own manifest.
  A signed page staged through the control pipe (ui-staged\current) is served instead of ui\; -Ui
  refuses while one is there, since it would change nothing.

  -Codec h264|jpeg switches the codec, with a new build or (no -Sha256) on the installed one: jpeg
  never opens an H.264 encoder, the way to a picture if the encoder misbehaves.
  -Relay on|off turns the path through PPM on or off on the installed build (not with -Sha256 or
  -Ui), without reinstalling: passkeys stay; with it off, the relay refuses every viewer and PPM
  cannot open a session. The service restarts, so an open session ends.
  -CheckOnly runs every read-only check and changes nothing (as a normal user it cannot look
  inside the program folder, so the installed page shows as unreadable there).

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File .\update.ps1 -Source .\dist -Sha256 <hash from the card>
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File .\update.ps1 -Source .\dist -Sha256 <hash from the card> -Ui .\dist\ui
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File .\update.ps1 -Ui .\dist\ui
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File .\update.ps1 -Codec jpeg
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File .\update.ps1 -Relay off
#>
[CmdletBinding()]
param(
  [string]$Source,
  [ValidatePattern('^[0-9a-fA-F]{64}$')][string]$Sha256,
  [string]$Ui,
  [ValidateSet('h264', 'jpeg')][string]$Codec,
  [ValidateSet('on', 'off')][string]$Relay,
  [ValidateRange(10, 600)][int]$WaitSeconds = 120,
  [switch]$CheckOnly
)
$ErrorActionPreference = 'Stop'
. (Join-Path (Split-Path -Parent $MyInvocation.MyCommand.Path) 'console-host-common.ps1')
if (-not $Source) { $Source = Split-Path -Parent $MyInvocation.MyCommand.Path }
if (-not $Sha256 -and -not $Ui -and -not $Codec -and -not $Relay) { throw 'Give -Source and -Sha256 for a new build, -Ui <folder> for a new viewer page, -Codec h264|jpeg to switch the codec, -Relay on|off for the path through PPM.' }
if (($Sha256 -or $Ui) -and $Relay) { throw '-Relay changes the installed build only: run it on its own, before or after the update. Nothing was changed.' }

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
if (-not $Sha256 -and -not $Ui) {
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
if ($Sha256 -and -not (Test-Path -LiteralPath $newExe)) { throw "Not found: $newExe" }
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
$oldHash = (Get-FileHash -LiteralPath $ExePath -Algorithm SHA256).Hash.ToLowerInvariant()
$newHash = $oldHash
if ($Sha256) {
  $expected = $Sha256.ToLowerInvariant()
  $newHash = (Get-FileHash -LiteralPath $newExe -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($newHash -ne $expected) { throw "SHA-256 of $newExe is $newHash, not the $expected on the card. Nothing was changed." }
}
$exeChanges = $newHash -ne $oldHash

# The viewer page: the new package must pass the service's own checks where it is now; the
# installed one is looked at only to say what it was and whether anything changes.
$UiNew = Join-Path $ProgramDir 'ui.new'
$UiPrev = Join-Path $ProgramDir 'ui.prev'
$UiFailed = Join-Path $ProgramDir 'ui.failed'
$StagedUi = Join-Path (Join-Path $ProgramDir 'ui-staged') 'current'
$uiCheck = $null
$oldUi = $null
$hadUi = $false
$uiChanges = $false
if ($Ui) {
  if (-not (Test-Path -LiteralPath $Ui -PathType Container)) { throw "Not a folder: $Ui. Nothing was changed." }
  $uiCheck = Test-UiPackage $Ui
  if (-not $uiCheck.ok) { throw ("Viewer package ${Ui}: " + ($uiCheck.problems -join '; ') + '. Nothing was changed.') }
  if (Test-Path -LiteralPath $StagedUi) { throw "A signed viewer page is staged ($StagedUi); the service serves it instead of ui\, so -Ui would change nothing. Nothing was changed." }
  $uiItem = Get-Item -LiteralPath $UiDir -Force -ErrorAction SilentlyContinue
  if ($uiItem -and (-not $uiItem.PSIsContainer -or ($uiItem.Attributes -band [IO.FileAttributes]::ReparsePoint))) { throw "$UiDir is not a plain folder. Nothing was changed." }
  $hadUi = [bool]$uiItem
  # $null when this account cannot read it (a -CheckOnly run as a normal user).
  if ($hadUi) { $oldUi = $(try { [void](Get-ChildItem -LiteralPath $UiDir -Force -ErrorAction Stop); Test-UiPackage $UiDir } catch { $null }) }
  $uiChanges = -not ($oldUi -and $oldUi.ok -and $oldUi.manifestSha256 -eq $uiCheck.manifestSha256)
}
if (-not $exeChanges -and -not $uiChanges) {
  if ($Ui) { throw 'That build and that viewer page are already installed. Nothing was changed.' }
  throw 'That build is already installed. Nothing was changed.'
}

# A test install past its expiry refuses to start whatever the build: every update would "fail".
# (A -CheckOnly run as a normal user may not read the data folder at all.)
if ($(try { Test-Path -LiteralPath $configFile } catch { $false })) {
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

function Format-UiState($u) {
  if (-not $u) { return '(unreadable here)' }
  if (-not $u.ok) { return ('does not match its manifest: ' + ($u.problems -join '; ')) }
  'version {0}, manifest SHA-256 {1}' -f $u.version, $u.manifestSha256
}

if ($CheckOnly) {
  Write-Host 'Check only: every check passed. Nothing was changed.'
  Write-Host ("  installed: {0}" -f $oldHash)
  if ($Sha256) { Write-Host ("  new:       {0} (matches the card){1}" -f $newHash, $(if ($exeChanges) { '' } else { '; already installed, the exe stays' })) }
  if ($Ui) {
    Write-Host ("  viewer page installed: {0}" -f $(if ($hadUi) { Format-UiState $oldUi } else { 'none' }))
    Write-Host ("  viewer page new:       {0} ({1}){2}" -f (Format-UiState $uiCheck), $Ui, $(if ($uiChanges) { '' } else { '; already installed, ui\ stays' }))
    Write-Host ("  signed page staged:    {0}" -f $(if (Test-Path -LiteralPath $StagedUi) { 'yes' } else { 'no' }))
  }
  Write-Host ("  service running now: {0}; port {1} answers now: {2}; will require the port after: {3}" -f $wasRunning, $Port, $portWasUp, $requirePort)
  Write-Host ("  restart-after-failure set: {0} (held off during the update)" -f $recovery)
  if ($Codec) { Write-Host ("  codec: {0} -> {1}" -f $prevCodec, $Codec) }
  if ($exeChanges) { Write-Host ("  would keep the installed exe as {0}" -f $PrevExePath) }
  if ($uiChanges) { Write-Host ("  would keep the installed page as {0} and require the service to report version {1}" -f $UiPrev, $uiCheck.version) }
  Write-Host ("  would wait up to {0} s for the service to come up" -f $WaitSeconds)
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

Update-Record @{ updatingTo = $newHash; previousSha256 = $oldHash; updatingUiTo = $(if ($uiChanges) { $uiCheck.manifestSha256 } else { $null }) }
$swapped = $false
$uiSwapped = $false
$updated = $false
$health = $null
$back = $null
try {
  # The new page is copied and checked next to the old one before the service stops.
  if ($uiChanges) {
    if (Test-Path -LiteralPath $UiNew) { Remove-TreeNoFollow $UiNew }
    Copy-UiPackage $Ui $UiNew
    $copiedUi = Test-UiPackage $UiNew
    if (-not $copiedUi.ok -or $copiedUi.manifestSha256 -ne $uiCheck.manifestSha256) { throw ('the copied viewer package does not match its manifest: ' + ($copiedUi.problems -join '; ')) }
  }
  if ($recovery) { Suspend-ServiceRecovery }
  if (-not (Stop-ConsoleHost)) { throw 'the service would not stop and its process is still running' }
  if ($Codec -and $Codec -ne $prevCodec) { Write-ConfigCodec $Codec }
  if ($exeChanges) {
    if (Test-Path -LiteralPath $PrevExePath) { Remove-Item -LiteralPath $PrevExePath -Force }
    Move-WithRetry $ExePath $PrevExePath
    $swapped = $true
    Copy-Item -LiteralPath $newExe -Destination $ExePath -Force
    Grant-UsersRunExe
    $copied = (Get-FileHash -LiteralPath $ExePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($copied -ne $newHash) { throw 'the copied exe does not match the card' }
  }
  if ($uiChanges) {
    if (Test-Path -LiteralPath $UiPrev) { Remove-TreeNoFollow $UiPrev }
    if ($hadUi) { Move-WithRetry $UiDir $UiPrev }
    $uiSwapped = $true
    Move-WithRetry $UiNew $UiDir
  }
  try { Start-Service -Name $ServiceName } catch { Write-Host "Start failed: $($_.Exception.Message)" }
  $health = Wait-Healthy -Seconds $WaitSeconds -RequirePort $requirePort
  if (-not $health.healthy) { throw ('the update did not come up within {0} s: {1}' -f $WaitSeconds, (Format-Health $health $requirePort)) }
  # The service checks ui\ only when it starts; a page it refused would leave it running without one.
  if ($Ui -and $health.uiVersion -ne $uiCheck.version) {
    throw ('the service serves viewer page {0}, not {1} (its log in {2} says why)' -f $(if ($health.uiVersion) { $health.uiVersion } else { 'none' }), $uiCheck.version, (Join-Path $DataDir 'logs'))
  }
  $updated = $true
} catch {
  Write-Host ("Update failed: {0}" -f $_.Exception.Message)
  if ($Codec -and $Codec -ne $prevCodec) {
    try { Write-ConfigCodec $prevCodec } catch { Write-Host "Could not put the codec back to ${prevCodec}: $($_.Exception.Message)" }
  }
  if ($swapped -or $uiSwapped) { [void](Stop-ConsoleHost) }
  if ($swapped) {
    Write-Host 'Putting the previous build back.'
    $failed = "$ExePath.failed"
    if (Test-Path -LiteralPath $ExePath) {
      if (Test-Path -LiteralPath $failed) { Remove-Item -LiteralPath $failed -Force }
      Move-WithRetry $ExePath $failed
    }
    Move-WithRetry $PrevExePath $ExePath
    Grant-UsersRunExe
  }
  if ($uiSwapped) {
    Write-Host 'Putting the previous viewer page back.'
    if (Test-Path -LiteralPath $UiDir) {
      if (Test-Path -LiteralPath $UiFailed) { Remove-TreeNoFollow $UiFailed }
      Move-WithRetry $UiDir $UiFailed
    }
    if ($hadUi) { Move-WithRetry $UiPrev $UiDir }
  }
  if (Test-Path -LiteralPath $UiNew) {
    try { Remove-TreeNoFollow $UiNew } catch { Write-Host "Could not remove ${UiNew}: $($_.Exception.Message)" }
  }
  if ($wasRunning -or $swapped -or $uiSwapped) {
    try { Start-Service -Name $ServiceName } catch { Write-Host "Start failed: $($_.Exception.Message)" }
    $back = Wait-Healthy -Seconds $WaitSeconds -RequirePort $requirePort
  }
} finally {
  if ($recovery) {
    try { Set-ServiceRecovery } catch { Write-Host "Could not restore restart-after-failure: $($_.Exception.Message). It stays off until set again (Set-ServiceRecovery in console-host-common.ps1)." }
  }
}

if ($updated) {
  $done = @{ exeSha256 = $newHash; updatedAt = (Get-Date).ToUniversalTime().ToString('o'); updatingTo = $null; updatingUiTo = $null; codec = $(if ($Codec) { $Codec } else { $prevCodec }) }
  if ($uiChanges) { $done.uiVersion = $uiCheck.version; $done.uiManifestSha256 = $uiCheck.manifestSha256 }
  Update-Record $done
  Write-Host ("Updated. Running {0}, version {1}, viewer page {2}." -f $newHash, $health.version, $(if ($health.uiVersion) { $health.uiVersion } else { 'none' }))
  if ($exeChanges) { Write-Host ("The previous build is kept as {0}." -f $PrevExePath) }
  if ($uiChanges -and $hadUi) { Write-Host ("The previous viewer page is kept as {0}." -f $UiPrev) }
  if (-not $wasRunning) {
    [void](Stop-ConsoleHost)
    Write-Host 'The service was stopped before the update, so it is stopped again.'
  }
  exit 0
}

$failedRecord = @{ updatingTo = $null; updatingUiTo = $null }
if ($exeChanges) { $failedRecord.lastFailedUpdate = $newHash }
if ($uiChanges) { $failedRecord.lastFailedUiUpdate = $uiCheck.manifestSha256 }
Update-Record $failedRecord
$now = (Get-FileHash -LiteralPath $ExePath -Algorithm SHA256 -ErrorAction SilentlyContinue).Hash
$now = if ($now) { $now.ToLowerInvariant() } else { '(missing)' }
Write-Host ("Installed now: {0} ({1})." -f $now, $(if ($now -eq $oldHash) { 'the previous build' } else { 'NOT the previous build' }))
if ($Ui) {
  $uiNow = $(if (Test-Path -LiteralPath $UiDir) { Test-UiPackage $UiDir } else { $null })
  $samePage = ($uiNow -and $oldUi -and $uiNow.manifestSha256 -eq $oldUi.manifestSha256) -or (-not $uiNow -and -not $hadUi)
  Write-Host ("Viewer page now: {0} ({1})." -f $(if ($uiNow) { Format-UiState $uiNow } else { 'none' }), $(if ($samePage) { 'the previous page' } else { 'NOT the previous page' }))
}
if ($back) { Write-Host ("Previous build: {0}." -f (Format-Health $back $requirePort)) }
if ($swapped) { Write-Host ("The failed build is kept as {0}.failed; the log is in {1}." -f $ExePath, (Join-Path $DataDir 'logs')) }
if ($uiSwapped) { Write-Host ("The failed viewer page is kept as {0}." -f $UiFailed) }
exit 1
