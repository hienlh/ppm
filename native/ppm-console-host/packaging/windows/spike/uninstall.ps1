<#
.SYNOPSIS
  Removes the PPM Console Host spike and checks that nothing is left. Run elevated.

.DESCRIPTION
  Works from install-record.json when it exists, and from the fixed names when it does not, so a
  half-finished install is removed too. Steps:
    1. stop the service and wait; end any process still running the spike's exe (by exact id)
    2. delete the service
    3. delete the firewall rule
    4. put SoftwareSASGeneration back as it was before set-sas-policy.ps1 (if that ran)
    5. delete the install folder
  Then checks each one and prints PASS or FAIL. Exit code 0 only when everything passed.
  -CheckOnly lists what is installed (no administrator needed) and changes nothing.
#>
[CmdletBinding()]
param([switch]$CheckOnly)
$ErrorActionPreference = 'Continue'

$ServiceName = 'PPMConsoleHostSpike'
$RuleName = 'PPM-ConsoleHostSpike-8444'
$InstallDir = Join-Path $env:ProgramFiles 'PPM Console Host Spike'
$Record = Join-Path $InstallDir 'install-record.json'
$PolicyKey = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System'

if (-not [Environment]::Is64BitProcess) { throw 'Run this from 64-bit PowerShell (32-bit PowerShell sees a different Program Files).' }
if ($CheckOnly) {
  Write-Host 'Check only: nothing will be changed.'
  Write-Host ("  service {0}: {1}" -f $ServiceName, [bool](Get-Service -Name $ServiceName -ErrorAction SilentlyContinue))
  Write-Host ("  firewall rule {0}: {1}" -f $RuleName, [bool](Get-NetFirewallRule -Name $RuleName -ErrorAction SilentlyContinue))
  Write-Host ("  folder {0}: {1}" -f $InstallDir, (Test-Path -LiteralPath $InstallDir))
  $current = (Get-ItemProperty -Path $PolicyKey -ErrorAction SilentlyContinue).SoftwareSASGeneration
  Write-Host ("  SoftwareSASGeneration: {0}" -f $(if ($null -eq $current) { '(absent)' } else { $current }))
  exit 0
}
$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
  throw 'Run this from an elevated PowerShell.'
}

$state = $null
$recordReadable = $true
$recordCopy = $null
if (Test-Path -LiteralPath $Record) {
  # Keep a copy outside the folder first: it holds the only record of the original policy value.
  $recordCopy = Join-Path $env:TEMP ("ppm-console-host-spike-install-record-{0}.json" -f (Get-Date -Format 'yyMMdd-HHmmss'))
  Copy-Item -LiteralPath $Record -Destination $recordCopy
  try { $state = Get-Content -LiteralPath $Record -Raw | ConvertFrom-Json } catch { $recordReadable = $false }
  if ($null -eq $state) { $recordReadable = $false }
}

# 1. Stop.
$svc = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
if ($svc -and $svc.Status -ne 'Stopped') {
  & sc.exe stop $ServiceName | Out-Null
  for ($i = 0; $i -lt 30; $i++) {
    Start-Sleep -Milliseconds 500
    $svc = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
    if (-not $svc -or $svc.Status -eq 'Stopped') { break }
  }
}
$exePath = Join-Path $InstallDir 'ppm-console-host-spike.exe'
foreach ($p in Get-CimInstance Win32_Process -Filter "Name = 'ppm-console-host-spike.exe'") {
  if ($p.ExecutablePath -and ($p.ExecutablePath -ieq $exePath)) {
    Write-Host ("Ending spike process {0}" -f $p.ProcessId)
    Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue
  }
}

# 2. Service.
if (Get-Service -Name $ServiceName -ErrorAction SilentlyContinue) {
  & sc.exe delete $ServiceName | Out-Null
}

# 3. Firewall rule.
Remove-NetFirewallRule -Name $RuleName -ErrorAction SilentlyContinue

# 4. Ctrl+Alt+Del policy, only if set-sas-policy.ps1 recorded a change.
$expectedSas = $null
$sasRecorded = $false
$sasRestored = $true
if ($state -and $state.sasPolicy) {
  $sasRecorded = $true
  try {
    if ($state.sasPolicy.existed) {
      $expectedSas = [int]$state.sasPolicy.previous
      Set-ItemProperty -Path $PolicyKey -Name 'SoftwareSASGeneration' -Value $expectedSas -Type DWord -ErrorAction Stop
    } else {
      Remove-ItemProperty -Path $PolicyKey -Name 'SoftwareSASGeneration' -ErrorAction SilentlyContinue
    }
  } catch { Write-Host "Could not restore SoftwareSASGeneration: $($_.Exception.Message)" }
  $sasRestored = ((Get-ItemProperty -Path $PolicyKey -ErrorAction SilentlyContinue).SoftwareSASGeneration -eq $expectedSas)
}

# 5. Folder (logs and config with it). Keep a copy of the log for the report first.
$logCopy = $null
# service.log is the current name; spike.log is what earlier builds wrote.
$log = @('logs\service.log', 'logs\spike.log') | ForEach-Object { Join-Path $InstallDir $_ } |
  Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
if ($log) {
  $logCopy = Join-Path $env:TEMP ("ppm-console-host-spike-{0}.log" -f (Get-Date -Format 'yyMMdd-HHmmss'))
  Copy-Item -LiteralPath $log -Destination $logCopy
}
if (-not $sasRestored -or -not $recordReadable) {
  Write-Host 'Keeping the install folder: the Ctrl+Alt+Del policy is not back to its recorded value, or the record could not be read.'
} elseif (Test-Path -LiteralPath $InstallDir) {
  Remove-Item -LiteralPath $InstallDir -Recurse -Force
}

# Self-check.
$results = [ordered]@{}
$results['service gone'] = -not (Get-Service -Name $ServiceName -ErrorAction SilentlyContinue)
$results['firewall rule gone'] = -not (Get-NetFirewallRule -Name $RuleName -ErrorAction SilentlyContinue)
$results['folder gone'] = -not (Test-Path -LiteralPath $InstallDir)
$results['no spike process'] = -not (Get-CimInstance Win32_Process -Filter "Name = 'ppm-console-host-spike.exe'" | Where-Object { $_.ExecutablePath -ieq $exePath })
$results['install record readable (or absent)'] = $recordReadable
$current = (Get-ItemProperty -Path $PolicyKey -ErrorAction SilentlyContinue).SoftwareSASGeneration
if ($sasRecorded) {
  $results['SoftwareSASGeneration restored'] = ($current -eq $expectedSas)
} else {
  $results['SoftwareSASGeneration untouched (no change recorded)'] = $true
}
$failed = 0
foreach ($k in $results.Keys) {
  $ok = [bool]$results[$k]
  if (-not $ok) { $failed++ }
  Write-Host ("{0}  {1}" -f $(if ($ok) { 'PASS' } else { 'FAIL' }), $k)
}
if ($logCopy) { Write-Host "Log copied to $logCopy" }
if ($recordCopy) { Write-Host "Install record copied to $recordCopy" }
if ($failed -gt 0) { exit 1 }
Write-Host 'Uninstalled cleanly.'
exit 0
