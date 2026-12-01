# Shared by install.ps1, update.ps1 and uninstall.ps1: the fixed names, and the checks and steps
# more than one of them needs. Dot-sourced; changes nothing by itself.

$ServiceName = 'PPMConsoleHost'
# The earlier test build; it must be removed (spike\uninstall.ps1) before this one is installed.
$LegacyServiceName = 'PPMConsoleHostSpike'
$RuleName = 'PPM-ConsoleHost-8444'
$Port = 8444
$ExeName = 'ppm-console-host.exe'
$ProgramDir = Join-Path $env:ProgramFiles 'PPM Console Host'
$DataDir = Join-Path $env:ProgramData 'PPM Console Host'
$ExePath = Join-Path $ProgramDir $ExeName
$PrevExePath = "$ExePath.prev"
$Record = Join-Path $DataDir 'install-record.json'
$PolicyKey = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System'

function Assert-64Bit {
  if (-not [Environment]::Is64BitProcess) { throw 'Run this from 64-bit PowerShell (32-bit PowerShell sees a different Program Files).' }
}

function Assert-Elevated {
  $principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
  if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Run this from an elevated PowerShell.' }
}

# SYSTEM and Administrators full, nothing inherited, nobody else.
function Set-AdminOnlyAcl([string]$Path) {
  & icacls.exe $Path /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' | Out-Null
  if ($LASTEXITCODE -ne 0) { throw "icacls failed on $Path" }
}

# Users may open the program folder itself (not list what else is in it) and run the exe, so
# `ppm-console-host.exe off` and `status` work from a normal shell.
function Grant-UsersRunExe {
  & icacls.exe $ProgramDir /grant '*S-1-5-32-545:(RX)' | Out-Null
  & icacls.exe $ExePath /grant '*S-1-5-32-545:(RX)' | Out-Null
  if ($LASTEXITCODE -ne 0) { throw "icacls failed on $ExePath" }
}

function Get-SasPolicy {
  $props = Get-ItemProperty -Path $PolicyKey -ErrorAction SilentlyContinue
  $existed = ($null -ne $props) -and ($null -ne $props.SoftwareSASGeneration)
  [pscustomobject]@{ existed = $existed; value = $(if ($existed) { [int]$props.SoftwareSASGeneration } else { $null }) }
}

function Format-SasPolicy($p) {
  if ($p.existed) { [string]$p.value } else { '(absent)' }
}

# Restart after a failure: 5 s, 30 s, then 60 s; the count resets after a day without failures.
# `failureflag 1` also counts a stop with an error code as a failure, not only a crash.
function Set-ServiceRecovery {
  & sc.exe failure $ServiceName reset= 86400 actions= restart/5000/restart/30000/restart/60000 | Out-Null
  if ($LASTEXITCODE -ne 0) { throw 'sc.exe failure did not apply the recovery actions.' }
  & sc.exe failureflag $ServiceName 1 | Out-Null
  if ($LASTEXITCODE -ne 0) { throw 'sc.exe failureflag did not apply.' }
}

# No restart actions, for the length of an update: Windows must not start a build that is being
# swapped out (a failed new build would otherwise be restarted mid-swap). `--%` passes the empty
# action list literally (Windows PowerShell drops an empty argument otherwise), so the service name
# is written out: it must stay equal to $ServiceName.
function Suspend-ServiceRecovery {
  & sc.exe --% failure PPMConsoleHost reset= 0 actions= ""
  if ($LASTEXITCODE -ne 0) { throw 'sc.exe failure could not clear the recovery actions.' }
}

function Get-TailscaleIPv4 {
  Get-NetIPAddress -InterfaceAlias 'Tailscale' -AddressFamily IPv4 -ErrorAction SilentlyContinue |
    Select-Object -First 1 -ExpandProperty IPAddress
}

function Test-Port([string]$Address, [int]$PortNumber, [int]$TimeoutMs = 1500) {
  if (-not $Address) { return $false }
  $client = New-Object Net.Sockets.TcpClient
  try {
    $pending = $client.BeginConnect($Address, $PortNumber, $null, $null)
    if (-not $pending.AsyncWaitHandle.WaitOne($TimeoutMs)) { return $false }
    $client.EndConnect($pending)
    return $true
  } catch { return $false } finally { $client.Close() }
}

# The service's `hello` through the control pipe, or $null when it does not answer.
function Get-ServiceHello {
  if (-not (Test-Path -LiteralPath $ExePath)) { return $null }
  $out = & $ExePath status 2>$null
  if ($LASTEXITCODE -ne 0 -or -not $out) { return $null }
  try { $hello = ($out | Select-Object -First 1) | ConvertFrom-Json } catch { return $null }
  if ($hello.ok -eq $true) { $hello } else { $null }
}

# Waits until the service runs, answers on its control pipe and on port 8444 of the Tailscale
# address, or the time is up. Returns what was seen.
function Wait-Healthy([int]$Seconds = 60) {
  $until = (Get-Date).AddSeconds($Seconds)
  $seen = [pscustomobject]@{ running = $false; control = $false; port = $false; version = $null }
  do {
    $svc = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
    $seen.running = [bool]($svc -and $svc.Status -eq 'Running')
    if ($seen.running) {
      $hello = Get-ServiceHello
      $seen.control = [bool]$hello
      if ($hello) { $seen.version = $hello.coreVersion }
      $seen.port = Test-Port (Get-TailscaleIPv4) $Port
    }
    if ($seen.running -and $seen.control -and $seen.port) { return $seen }
    Start-Sleep -Milliseconds 1000
  } while ((Get-Date) -lt $until)
  $seen
}

# Stops the service and ends any process still running this install's exe (by exact path, never
# by image name: another copy elsewhere is not ours to end). Returns $true when nothing is left.
function Stop-ConsoleHost {
  $svc = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
  if ($svc -and $svc.Status -ne 'Stopped') {
    & sc.exe stop $ServiceName | Out-Null
    for ($i = 0; $i -lt 60; $i++) {
      Start-Sleep -Milliseconds 500
      $svc = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
      if (-not $svc -or $svc.Status -eq 'Stopped') { break }
    }
  }
  foreach ($p in Get-CimInstance Win32_Process -Filter "Name = '$ExeName'") {
    if ($p.ExecutablePath -and ($p.ExecutablePath -ieq $ExePath)) {
      Write-Host ("Ending process {0} ({1})" -f $p.ProcessId, $p.ExecutablePath)
      Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue
    }
  }
  Start-Sleep -Milliseconds 300
  -not (Get-CimInstance Win32_Process -Filter "Name = '$ExeName'" | Where-Object { $_.ExecutablePath -ieq $ExePath })
}

# One code per path, each on a cleared screen, never stored and never in the summary: the
# screenshot people take of the result must not contain a code.
function Show-EnrollCodes([string[]]$Paths) {
  Write-Host ''
  Write-Host 'Enrollment codes come next, each on a screen of its own, valid 10 minutes, usable once.'
  Write-Host 'Do NOT take a screenshot while one is shown. Press Enter to continue.'
  [void](Read-Host)
  foreach ($p in $Paths) {
    Clear-Host
    $reply = & $ExePath enroll-code $p 2>&1
    $code = $null
    try { $code = (($reply | Select-Object -First 1) | ConvertFrom-Json).code } catch { $code = $null }
    if ($code) {
      Write-Host ("Enrollment code for the {0} path (shown once). Do NOT take a screenshot now." -f $p)
      Write-Host ''
      Write-Host ("  {0}" -f $code)
      Write-Host ''
      Write-Host 'Enter it on your device, then press Enter to hide it.'
    } else {
      Write-Host ("No {0} code: the service did not give one. Get one later with: & `"{1}`" enroll-code {0}" -f $p, $ExePath)
      Write-Host 'Press Enter to continue.'
    }
    [void](Read-Host)
    Clear-Host
    $code = $null
    $reply = $null
  }
}

function Show-Commands {
  $here = $PSScriptRoot
  Write-Host 'Commands:'
  Write-Host ('  Status (any shell):        & "' + $ExePath + '" status')
  Write-Host ('  Turn off (any shell):      & "' + $ExePath + '" off')
  Write-Host  '  Start (elevated):          Start-Service PPMConsoleHost'
  Write-Host ('  New code (elevated):       & "' + $ExePath + '" enroll-code direct|relay')
  Write-Host ('  Reopen a locked path:      & "' + $ExePath + '" reopen direct|relay')
  Write-Host ('  Update (elevated):         powershell -ExecutionPolicy Bypass -File "' + (Join-Path $here 'update.ps1') + '" -Source <folder> -Sha256 <hash>')
  Write-Host ('  Uninstall (elevated):      powershell -ExecutionPolicy Bypass -File "' + (Join-Path $here 'uninstall.ps1') + '"')
}
