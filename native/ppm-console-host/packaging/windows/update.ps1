<#
.SYNOPSIS
  Replaces the installed ppm-console-host.exe with a new build, and puts the old one back by
  itself if the new one does not come up. Run from an elevated 64-bit PowerShell.

.DESCRIPTION
  1. Checks the new exe's SHA-256 against -Sha256 (the hash printed on the card) before touching
     anything.
  2. Stops the service and ends its processes (by exact path).
  3. Keeps the running exe as ppm-console-host.exe.prev (replacing an older .prev), copies the
     new one in, and checks the copy's hash.
  4. Starts the service and waits up to -WaitSeconds (60) for it to run, answer on its control
     pipe and answer on port 8444 of the Tailscale address.
  5. If it does not: stops it, keeps the failed build as .failed, puts .prev back, starts it again
     and says so (exit code 1).
  Configuration, passkeys and logs in C:\ProgramData\PPM Console Host are not touched.

  -CheckOnly runs every read-only check (no administrator needed) and changes nothing.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File .\update.ps1 -Source .\dist -Sha256 <hash from the card>
#>
[CmdletBinding()]
param(
  [string]$Source,
  [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{64}$')][string]$Sha256,
  [ValidateRange(10, 600)][int]$WaitSeconds = 60,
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
if (-not (Test-Path -LiteralPath $ExePath)) { throw "$ExePath is missing; uninstall.ps1, then install.ps1." }
$expected = $Sha256.ToLowerInvariant()
$newHash = (Get-FileHash -LiteralPath $newExe -Algorithm SHA256).Hash.ToLowerInvariant()
if ($newHash -ne $expected) { throw "SHA-256 of $newExe is $newHash, not the $expected on the card. Nothing was changed." }
$oldHash = (Get-FileHash -LiteralPath $ExePath -Algorithm SHA256).Hash.ToLowerInvariant()
if ($newHash -eq $oldHash) { throw 'That build is already installed. Nothing was changed.' }

if ($CheckOnly) {
  Write-Host 'Check only: every check passed. Nothing was changed.'
  Write-Host ("  installed: {0}" -f $oldHash)
  Write-Host ("  new:       {0} (matches the card)" -f $newHash)
  Write-Host ("  would keep the installed exe as {0} and wait {1} s for the new one" -f $PrevExePath, $WaitSeconds)
  exit 0
}

function Update-Record([hashtable]$Changes) {
  if (-not (Test-Path -LiteralPath $Record)) { return }
  $r = Get-Content -LiteralPath $Record -Raw | ConvertFrom-Json
  foreach ($k in $Changes.Keys) { $r | Add-Member -NotePropertyName $k -NotePropertyValue $Changes[$k] -Force }
  $r | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $Record -Encoding UTF8
}

function Install-Exe([string]$From) {
  Copy-Item -LiteralPath $From -Destination $ExePath -Force
  Grant-UsersRunExe
}

# A real install restarts after failures; not while its exe is being swapped.
$recovery = $false
if (Test-Path -LiteralPath $Record) {
  try { $recovery = [bool]((Get-Content -LiteralPath $Record -Raw | ConvertFrom-Json).recovery) } catch { $recovery = $false }
}
if ($recovery) { Suspend-ServiceRecovery | Out-Null }

# A process that just ended can hold its exe for a moment; a rollback must not give up on that.
function Move-WithRetry([string]$From, [string]$To) {
  for ($i = 1; $i -le 10; $i++) {
    try { Move-Item -LiteralPath $From -Destination $To -Force -ErrorAction Stop; return } catch {
      if ($i -eq 10) { throw "Could not move $From to ${To}: $($_.Exception.Message). Put it back by hand, then Start-Service $ServiceName." }
      Start-Sleep -Milliseconds 500
    }
  }
}

# 2. Stop.
if (-not (Stop-ConsoleHost)) {
  if ($recovery) { Set-ServiceRecovery }
  throw 'The service would not stop and its process is still running. Nothing was replaced.'
}

# 3. Swap, keeping the running build as .prev.
if (Test-Path -LiteralPath $PrevExePath) { Remove-Item -LiteralPath $PrevExePath -Force }
Move-Item -LiteralPath $ExePath -Destination $PrevExePath
Install-Exe $newExe
$copied = (Get-FileHash -LiteralPath $ExePath -Algorithm SHA256).Hash.ToLowerInvariant()
Update-Record @{ updatingTo = $newHash; previousSha256 = $oldHash }

# 4. Start and wait.
$health = $null
if ($copied -eq $newHash) {
  try { Start-Service -Name $ServiceName } catch { Write-Host "Start failed: $($_.Exception.Message)" }
  $health = Wait-Healthy -Seconds $WaitSeconds
}
if ($health -and $health.running -and $health.control -and $health.port) {
  if ($recovery) { Set-ServiceRecovery }
  Update-Record @{ exeSha256 = $newHash; updatedAt = (Get-Date).ToUniversalTime().ToString('o'); updatingTo = $null }
  Write-Host ("Updated. Running {0}, version {1}." -f $newHash, $health.version)
  Write-Host ("The previous build is kept as {0}." -f $PrevExePath)
  exit 0
}

# 5. Back to the previous build.
$why = if ($copied -ne $newHash) { 'the copied exe did not match' } elseif (-not $health.running) { 'the service did not run' } elseif (-not $health.control) { 'the control pipe did not answer' } else { "port $Port on Tailscale did not answer" }
Write-Host ("The new build did not come up within {0} s ({1}). Putting the previous build back." -f $WaitSeconds, $why)
[void](Stop-ConsoleHost)
$failed = "$ExePath.failed"
if (Test-Path -LiteralPath $failed) { Remove-Item -LiteralPath $failed -Force }
Move-WithRetry $ExePath $failed
Move-WithRetry $PrevExePath $ExePath
Grant-UsersRunExe
try { Start-Service -Name $ServiceName } catch { Write-Host "Start failed: $($_.Exception.Message)" }
$back = Wait-Healthy -Seconds $WaitSeconds
if ($recovery) { Set-ServiceRecovery }
Update-Record @{ updatingTo = $null; lastFailedUpdate = $newHash }
$restored = (Get-FileHash -LiteralPath $ExePath -Algorithm SHA256).Hash.ToLowerInvariant()
Write-Host ("Previous build back: {0} (hash {1}). Running: {2}, control pipe: {3}, port {4}: {5}." -f ($restored -eq $oldHash), $restored, $back.running, $back.control, $Port, $back.port)
Write-Host ("The failed build is kept as {0}; the log is in {1}." -f $failed, (Join-Path $DataDir 'logs'))
exit 1
