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
# The viewer page the service serves on its direct port (`ppm-console-ui`), next to the program.
$UiDir = Join-Path $ProgramDir 'ui'
$Record = Join-Path $DataDir 'install-record.json'
$PolicyKey = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System'
$SidSystem = 'S-1-5-18'
$SidAdministrators = 'S-1-5-32-544'

function Assert-64Bit {
  if (-not [Environment]::Is64BitProcess) { throw 'Run this from 64-bit PowerShell (32-bit PowerShell sees a different Program Files).' }
}

function Assert-Elevated {
  $principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
  if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Run this from an elevated PowerShell.' }
}


# Creates a folder that is SYSTEM and Administrators only from its first moment, owned by
# Administrators: users may create folders in C:\ProgramData, so there must be no moment in which
# the folder carries the inherited ACL. Refuses if anything was already there.
function New-AdminOnlyDirectory([string]$Path) {
  if (Test-Path -LiteralPath $Path) { throw "$Path already exists." }
  $sec = New-Object System.Security.AccessControl.DirectorySecurity
  $sec.SetAccessRuleProtection($true, $false)
  foreach ($sid in @($SidSystem, $SidAdministrators)) {
    $id = New-Object System.Security.Principal.SecurityIdentifier($sid)
    $sec.AddAccessRule((New-Object System.Security.AccessControl.FileSystemAccessRule($id, 'FullControl', 'ContainerInherit,ObjectInherit', 'None', 'Allow')))
  }
  $sec.SetOwner((New-Object System.Security.Principal.SecurityIdentifier($SidAdministrators)))
  [void][IO.Directory]::CreateDirectory($Path, $sec)
  if (-not (Test-TrustedFolder $Path)) { throw "$Path was created by someone else in the meantime; run uninstall.ps1." }
}

# A folder an elevated script may trust: a real folder (not a junction or link), owned by SYSTEM or
# Administrators, and nobody else allowed to write into it. A normal user can create a folder of the
# same name in C:\ProgramData with a record of their own in it; nothing in such a folder is read.
function Test-TrustedFolder([string]$Path) {
  $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
  if (-not $item -or -not $item.PSIsContainer) { return $false }
  if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { return $false }
  # A folder whose ACL cannot even be read is not one to trust (and must not stop the script).
  try { $acl = Get-Acl -LiteralPath $Path -ErrorAction Stop } catch { return $false }
  $sidType = [System.Security.Principal.SecurityIdentifier]
  $owner = $acl.GetOwner($sidType).Value
  if (@($SidSystem, $SidAdministrators) -notcontains $owner) { return $false }
  # WriteData, AppendData, WriteExtendedAttributes, DeleteSubdirectoriesAndFiles, WriteAttributes,
  # Delete, ChangePermissions, TakeOwnership.
  $writeMask = 2 + 4 + 16 + 64 + 256 + 65536 + 262144 + 524288
  foreach ($rule in $acl.GetAccessRules($true, $true, $sidType)) {
    $sid = $rule.IdentityReference.Value
    if ($rule.AccessControlType -eq 'Allow' -and @($SidSystem, $SidAdministrators) -notcontains $sid -and (([int]$rule.FileSystemRights) -band $writeMask)) { return $false }
  }
  $true
}

# Deletes a folder tree without ever following a link or junction at any depth: Windows PowerShell
# 5.1's Remove-Item -Recurse walks into a junction and deletes what it points to (PowerShell issue
# #621), and a service allowed to write somewhere inside (the tunnel service in tunnel-log\) could
# plant one there for an elevated uninstall to follow. Each reparse point is removed as a link.
function Remove-TreeNoFollow([string]$Path) {
  $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
  if (-not $item) { return }
  if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
    if ($item.PSIsContainer) { [IO.Directory]::Delete($item.FullName, $false) } else { [IO.File]::Delete($item.FullName) }
    return
  }
  if ($item.PSIsContainer) {
    foreach ($child in @(Get-ChildItem -LiteralPath $item.FullName -Force -ErrorAction SilentlyContinue)) { Remove-TreeNoFollow $child.FullName }
    [IO.Directory]::Delete($item.FullName, $false)
  } else {
    # A read-only file would refuse deletion.
    $item.Attributes = [IO.FileAttributes]::Normal
    [IO.File]::Delete($item.FullName)
  }
}

# Sets one field of config.json, keeping every other field as it is (update.ps1's -Codec and
# -Relay). The service reads the file at its start; it ignores the byte-order mark PowerShell 5.1
# writes.
function Set-ConfigValue([string]$File, [string]$Name, $Value) {
  $c = Get-Content -LiteralPath $File -Raw | ConvertFrom-Json
  $c | Add-Member -NotePropertyName $Name -NotePropertyValue $Value -Force
  $c | ConvertTo-Json | Set-Content -LiteralPath $File -Encoding UTF8
}

# Users may open the program folder itself (not list what else is in it) and run the exe, so
# `ppm-console-host.exe off` and `status` work from a normal shell.
function Grant-UsersRunExe {
  & icacls.exe $ProgramDir /grant '*S-1-5-32-545:(RX)' | Out-Null
  if ($LASTEXITCODE -ne 0) { throw "icacls failed on $ProgramDir" }
  & icacls.exe $ExePath /grant '*S-1-5-32-545:(RX)' | Out-Null
  if ($LASTEXITCODE -ne 0) { throw "icacls failed on $ExePath" }
}

# Runs the installed exe and never throws: in Windows PowerShell 5.1 a native program's stderr,
# redirected, becomes an error record, and under ErrorActionPreference Stop the first line of it
# would end the calling script (measured 01/12).
function Invoke-ConsoleHostExe([string[]]$Arguments) {
  $ErrorActionPreference = 'Continue'
  $lines = @()
  $code = -1
  if (Test-Path -LiteralPath $ExePath) {
    try {
      $lines = @(& $ExePath @Arguments 2>$null)
      $code = $LASTEXITCODE
    } catch { $lines = @(); $code = -1 }
  }
  [pscustomobject]@{ code = $code; lines = $lines }
}

# Checks a viewer package folder the way the service does before serving it: manifest.json names
# ppm-console-ui, every listed file is a plain file (no link) with a flat name, the stated size and
# SHA-256, index.html is among them, and the folder holds nothing the manifest does not list. The one
# exception is the release signature beside the manifest, manifest.json.minisig (a released package
# is the folder plus its signature): allowed under that exact name as a plain file, never listed in
# the manifest, and never copied by Copy-UiPackage.
$UiSignatureName = 'manifest.json.minisig'
function Test-UiPackage([string]$Dir) {
  $problems = @()
  $m = $null
  $manifest = Join-Path $Dir 'manifest.json'
  if (-not (Test-Path -LiteralPath $manifest -PathType Leaf)) {
    return [pscustomobject]@{ ok = $false; problems = @("no manifest.json in $Dir"); version = $null; manifestSha256 = $null }
  }
  try { $m = Get-Content -LiteralPath $manifest -Raw | ConvertFrom-Json } catch { $problems += 'manifest.json is not readable JSON' }
  $listed = @{}
  if ($m) {
    if ($m.name -ne 'ppm-console-ui') { $problems += "manifest names $($m.name), not ppm-console-ui" }
    foreach ($f in @($m.files)) {
      $name = [string]$f.path
      # No trailing dot: Windows drops it when it opens a file, so 'manifest.json.minisig.' would name the signature.
      if ($name -cnotmatch '^[A-Za-z0-9_-]([A-Za-z0-9._-]{0,98}[A-Za-z0-9_-])?$' -or $name.Contains('..') -or $name -ieq 'manifest.json' -or $name -ieq $UiSignatureName) { $problems += "file name '$name' is not allowed"; continue }
      if ($listed.ContainsKey($name)) { $problems += "$name is listed twice"; continue }
      $listed[$name] = $true
      $item = Get-Item -LiteralPath (Join-Path $Dir $name) -Force -ErrorAction SilentlyContinue
      if (-not $item -or $item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) { $problems += "$name is missing or not a plain file"; continue }
      if ($item.Length -ne [int64]$f.size) { $problems += "$name is $($item.Length) bytes, the manifest says $($f.size)"; continue }
      $hash = (Get-FileHash -LiteralPath $item.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
      if ($hash -ne ([string]$f.sha256).ToLowerInvariant()) { $problems += "$name does not match its SHA-256 in the manifest" }
    }
    if (-not $listed.ContainsKey('index.html')) { $problems += 'no index.html' }
    foreach ($c in Get-ChildItem -LiteralPath $Dir -Force) {
      if ($c.Name -ceq $UiSignatureName) {
        if ($c.PSIsContainer -or ($c.Attributes -band [IO.FileAttributes]::ReparsePoint)) { $problems += "$($c.Name) is not a plain file" }
        continue
      }
      if ($c.Name -cne 'manifest.json' -and -not $listed.ContainsKey($c.Name)) { $problems += "$($c.Name) is in the folder but not in the manifest" }
    }
  }
  [pscustomobject]@{
    ok             = ($problems.Count -eq 0)
    problems       = $problems
    version        = $(if ($m) { [string]$m.version } else { $null })
    manifestSha256 = (Get-FileHash -LiteralPath $manifest -Algorithm SHA256).Hash.ToLowerInvariant()
  }
}

# Copies exactly the manifest and the files it lists (nothing else in the source folder; the release
# signature stays behind, since the installed folder is checked by hash and never re-verified).
function Copy-UiPackage([string]$From, [string]$To) {
  $m = Get-Content -LiteralPath (Join-Path $From 'manifest.json') -Raw | ConvertFrom-Json
  New-Item -ItemType Directory -Path $To -Force | Out-Null
  Copy-Item -LiteralPath (Join-Path $From 'manifest.json') -Destination (Join-Path $To 'manifest.json')
  foreach ($f in @($m.files)) { Copy-Item -LiteralPath (Join-Path $From ([string]$f.path)) -Destination (Join-Path $To ([string]$f.path)) }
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

# Whether Windows would restart the service after a failure, as Windows itself reports it.
function Test-ServiceRecovery {
  $ErrorActionPreference = 'Continue'
  $q = (& sc.exe qfailure $ServiceName 2>$null) | Out-String
  $q -match 'RESTART'
}

# No restart actions, for the length of an update: Windows must not start a build that is being
# swapped out (a failed new build would otherwise be restarted mid-swap). `--%` passes the empty
# action list literally (Windows PowerShell drops an empty argument otherwise), so the service name
# is written out: it must stay equal to $ServiceName. Checked afterwards.
function Suspend-ServiceRecovery {
  & sc.exe --% failure PPMConsoleHost reset= 0 actions= ""
  if ($LASTEXITCODE -ne 0 -or (Test-ServiceRecovery)) { throw 'Could not clear the recovery actions; nothing was replaced.' }
}

# The command line Windows runs for the service. Quoted: an unquoted path with spaces would let
# Windows try C:\Program.exe first.
$ServiceImagePath = "`"$ExePath`" service"

# Whether the installed service still runs exactly this install's exe.
function Test-ServiceImagePath {
  $svc = Get-CimInstance Win32_Service -Filter "Name = '$ServiceName'" -ErrorAction SilentlyContinue
  $svc -and ($svc.PathName -eq $ServiceImagePath)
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

# The service's `hello` through the control pipe, or $null when it does not answer (the exe gives
# up after 5 s).
function Get-ServiceHello {
  $r = Invoke-ConsoleHostExe @('status')
  if ($r.code -ne 0 -or $r.lines.Count -eq 0) { return $null }
  try { $hello = $r.lines[0] | ConvertFrom-Json } catch { return $null }
  if ($hello.ok -eq $true) { $hello } else { $null }
}

# Waits until the service runs, answers on its control pipe and (when -RequirePort) on port 8444 of
# the Tailscale address, and stays that way for -StableSeconds; or the time is up. Every pass looks
# afresh, so a service that answered once and then died does not count.
function Wait-Healthy([int]$Seconds = 120, [bool]$RequirePort = $true, [int]$StableSeconds = 10) {
  $until = (Get-Date).AddSeconds($Seconds)
  $healthySince = $null
  do {
    $seen = [pscustomobject]@{ running = $false; control = $false; port = $false; version = $null; uiVersion = $null; healthy = $false }
    $svc = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
    $seen.running = [bool]($svc -and $svc.Status -eq 'Running')
    if ($seen.running) {
      $hello = Get-ServiceHello
      $seen.control = [bool]$hello
      if ($hello) { $seen.version = $hello.coreVersion; $seen.uiVersion = $hello.uiVersion }
      $seen.port = Test-Port (Get-TailscaleIPv4) $Port
    }
    if ($seen.running -and $seen.control -and ($seen.port -or -not $RequirePort)) {
      if (-not $healthySince) { $healthySince = Get-Date }
      if (((Get-Date) - $healthySince).TotalSeconds -ge $StableSeconds) {
        $seen.healthy = $true
        return $seen
      }
    } else {
      $healthySince = $null
    }
    Start-Sleep -Milliseconds 1000
  } while ((Get-Date) -lt $until)
  $seen
}

function Format-Health($h, [bool]$RequirePort) {
  if (-not $h) { return 'not checked' }
  if (-not $h.running) { return 'the service is not running' }
  if (-not $h.control) { return 'the control pipe does not answer' }
  if ($RequirePort -and -not $h.port) { return "port $Port on Tailscale does not answer" }
  if (-not $h.healthy) { return 'it did not stay up' }
  'healthy'
}

# Stops the service and ends any process still running this install's exe (by exact path, never
# by image name: another copy elsewhere is not ours to end). Returns $true when nothing is left.
function Stop-ConsoleHost {
  $ErrorActionPreference = 'Continue'
  $svc = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
  if ($svc -and $svc.Status -ne 'Stopped') {
    & sc.exe stop $ServiceName 2>$null | Out-Null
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

# Clears the window; in Windows Terminal also its scrollback, which Clear-Host leaves behind there,
# so a code cannot be found again by scrolling up.
function Clear-Screen {
  Clear-Host
  if ($env:WT_SESSION) { [Console]::Write("$([char]27)[3J") }
}

# `enroll-code` through the exe: the reply's code and refusal, and the QR lines that follow it.
# The QR code is block characters, so the exe's output is read as UTF-8, not the console code page.
function Invoke-EnrollCodeExe([string[]]$Arguments) {
  $previousEncoding = $null
  try { $previousEncoding = [Console]::OutputEncoding; [Console]::OutputEncoding = [Text.Encoding]::UTF8 } catch { $previousEncoding = $null }
  try { $run = Invoke-ConsoleHostExe $Arguments } finally { if ($previousEncoding) { try { [Console]::OutputEncoding = $previousEncoding } catch { } } }
  $code = $null
  $why = $null
  if ($run.lines.Count -gt 0) {
    try { $reply = $run.lines[0] | ConvertFrom-Json; $code = $reply.code; $why = $reply.error } catch { $code = $null }
  }
  if ($run.code -ne 0) { $code = $null }
  [pscustomobject]@{ code = $code; why = $why; lines = $run.lines }
}

# One code per path, each on a cleared screen, never stored and never in the summary: the
# screenshot people take of the result must not contain a code. Under each code the exe draws a QR
# code of the enrollment link when it knows the page: a phone scans it instead of typing the code.
# For the relay that page is PPM's, so the QR needs -PpmUrl (or a relay passkey enrolled before).
function Show-EnrollCodes([string[]]$Paths, [string]$PpmUrl = '') {
  Write-Host ''
  Write-Host 'Enrollment codes come next, each on a screen of its own, valid 10 minutes, usable once.'
  Write-Host 'Do NOT take a screenshot while one is shown. Press Enter to continue.'
  [void](Read-Host)
  foreach ($p in $Paths) {
    Clear-Screen
    $exeArgs = @('enroll-code', $p)
    if ($p -eq 'relay' -and $PpmUrl) { $exeArgs += $PpmUrl }
    $r = Invoke-EnrollCodeExe $exeArgs
    # A PPM address the service refused (plain HTTP, a quick tunnel, an IP) refuses the whole request
    # before any code exists: ask again without it, so the install still shows a code.
    if ($r.code -eq $null -and $exeArgs.Count -gt 2 -and "$($r.why)" -like 'ppmOrigin*') {
      Write-Host ("No QR code for the relay: {0}" -f $r.why)
      Write-Host ''
      $r = Invoke-EnrollCodeExe @('enroll-code', $p)
    }
    $code = $r.code
    $why = $r.why
    if ($code) {
      Write-Host ("Enrollment code for the {0} path (shown once). Do NOT take a screenshot now." -f $p)
      Write-Host ''
      Write-Host ("  {0}" -f $code)
      Write-Host ''
      if ($r.lines.Count -gt 1) {
        $r.lines | Select-Object -Skip 1 | ForEach-Object { Write-Host $_ }
        Write-Host ''
      } elseif ($p -eq 'relay') {
        Write-Host 'No QR code: give PPM''s address (install.ps1 -PpmUrl https://<PPM address>, or enroll-code relay https://<PPM address>) to get one.'
        Write-Host ''
      }
      Write-Host 'Enter it (or scan the QR code) on your device, then press Enter to hide it.'
    } else {
      if ($why) { Write-Host ("The service refused: {0}" -f $why) }
      Write-Host ("No {0} code: the service did not give one. Get one later with: & `"{1}`" enroll-code {0}" -f $p, $ExePath)
      Write-Host 'Press Enter to continue.'
    }
    [void](Read-Host)
    Clear-Screen
    $code = $null
    $r = $null
  }
}

function Show-Commands {
  $here = $PSScriptRoot
  Write-Host 'Commands:'
  Write-Host ('  Status (any shell):        & "' + $ExePath + '" status')
  Write-Host ('  Turn off (any shell):      & "' + $ExePath + '" off')
  Write-Host  '  Start (elevated):          Start-Service PPMConsoleHost'
  Write-Host ('  New code (elevated):       & "' + $ExePath + '" enroll-code direct|relay [https://<PPM address>]')
  Write-Host ('  Reopen a locked path:      & "' + $ExePath + '" reopen direct|relay')
  Write-Host ('  Update (elevated):         powershell -ExecutionPolicy Bypass -File "' + (Join-Path $here 'update.ps1') + '" -Source <folder> -Sha256 <hash> [-Ui <folder>\ui]')
  Write-Host ('  Uninstall (elevated):      powershell -ExecutionPolicy Bypass -File "' + (Join-Path $here 'uninstall.ps1') + '"')
}
