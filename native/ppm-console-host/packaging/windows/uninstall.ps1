<#
.SYNOPSIS
  Removes PPM Console Host and checks that nothing is left. Run from an elevated 64-bit PowerShell.

.DESCRIPTION
  Works from install-record.json when it exists, and from the fixed names when it does not, so a
  half-finished install is removed too. Steps:
    0. if the tunnel door's pieces are there (tunnel-install.ps1): stop and delete the tunnel service
       and its firewall rules (its folders go with the two below)
    1. stop the service; end any process still running this install's exe (by exact path)
    2. delete the service (its recovery settings go with it)
    3. delete the firewall rule
    4. put SoftwareSASGeneration back as it was, if install.ps1 -Sas changed it
    5. copy the log and the record to %TEMP%, then delete C:\Program Files\PPM Console Host and
       C:\ProgramData\PPM Console Host (passkeys and lockouts with it)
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
  $svc = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
  Write-Host 'Check only: nothing will be changed.'
  Write-Host ("  service {0}: {1}" -f $ServiceName, $(if ($svc) { "$($svc.Status), $($svc.StartType)" } else { 'absent' }))
  Write-Host ("  firewall rule {0}: {1}" -f $RuleName, [bool](Get-NetFirewallRule -Name $RuleName -ErrorAction SilentlyContinue))
  Write-Host ("  folder {0}: {1}" -f $ProgramDir, (Test-Path -LiteralPath $ProgramDir))
  Write-Host ("  folder {0}: {1}" -f $DataDir, (Test-Path -LiteralPath $DataDir))
  Write-Host ("  SoftwareSASGeneration: {0}" -f (Format-SasPolicy (Get-SasPolicy)))
  $tsvc = Get-Service -Name $TunnelServiceName -ErrorAction SilentlyContinue
  Write-Host ("  tunnel service {0}: {1}; tunnel firewall rules: {2}" -f $TunnelServiceName, $(if ($tsvc) { "$($tsvc.Status)" } else { 'absent' }), (Get-TunnelRulesPresent).Count)
  if (Get-Service -Name $LegacyServiceName -ErrorAction SilentlyContinue) {
    Write-Host ("  the earlier test build ({0}) is installed too; spike\uninstall.ps1 removes it" -f $LegacyServiceName)
  }
  exit 0
}
Assert-Elevated

$stamp = Get-Date -Format 'yyMMdd-HHmmss'
$state = $null
$recordReadable = $true
$recordCopy = $null
# Only a folder made by the installer is trusted: a normal user can create one of the same name in
# C:\ProgramData with a record of their own (for example a policy value to write into HKLM).
$dataTrusted = -not (Test-Path -LiteralPath $DataDir) -or (Test-TrustedFolder $DataDir)
if (-not $dataTrusted) {
  Write-Host "$DataDir was not made by the installer (wrong owner, writable by others, or a link): nothing in it is read."
  $recordReadable = $false
} elseif (Test-Path -LiteralPath $Record) {
  # A copy outside the folder first: it holds the only record of the original policy value.
  $recordCopy = Join-Path $env:TEMP "ppm-console-host-install-record-$stamp.json"
  Copy-Item -LiteralPath $Record -Destination $recordCopy
  try { $state = Get-Content -LiteralPath $Record -Raw | ConvertFrom-Json } catch { $recordReadable = $false }
  if ($null -eq $state) { $recordReadable = $false }
}

# 0. The tunnel door's service and rules, if tunnel-install.ps1 put them there.
if (Get-Service -Name $TunnelServiceName -ErrorAction SilentlyContinue) {
  Stop-Service -Name $TunnelServiceName -Force -ErrorAction SilentlyContinue
  Stop-TunnelProcesses
  & sc.exe delete $TunnelServiceName | Out-Null
  for ($i = 0; $i -lt 20 -and (Get-Service -Name $TunnelServiceName -ErrorAction SilentlyContinue); $i++) { Start-Sleep -Milliseconds 250 }
}
Stop-TunnelProcesses
Remove-TunnelRules

# 1. Stop.
$stopped = Stop-ConsoleHost

# 2. Service.
if (Get-Service -Name $ServiceName -ErrorAction SilentlyContinue) {
  & sc.exe delete $ServiceName | Out-Null
  for ($i = 0; $i -lt 20 -and (Get-Service -Name $ServiceName -ErrorAction SilentlyContinue); $i++) { Start-Sleep -Milliseconds 250 }
}

# 3. Firewall rule.
Remove-NetFirewallRule -Name $RuleName -ErrorAction SilentlyContinue

# 4. Ctrl+Alt+Del policy, only if install.ps1 recorded a change.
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
  $sasRestored = ((Get-SasPolicy).value -eq $expectedSas)
}

# 5. Folders. The log is copied out first, for the report.
$logCopy = $null
$log = Join-Path $DataDir 'logs\service.log'
if (Test-Path -LiteralPath $log) {
  $logCopy = Join-Path $env:TEMP "ppm-console-host-$stamp.log"
  Copy-Item -LiteralPath $log -Destination $logCopy
}
$dataItem = Get-Item -LiteralPath $DataDir -Force -ErrorAction SilentlyContinue
if ($dataItem -and ($dataItem.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
  # A link: remove the link itself, never what it points to.
  [IO.Directory]::Delete($DataDir, $false)
} elseif ($dataTrusted -and (-not $sasRestored -or -not $recordReadable)) {
  Write-Host 'Keeping C:\ProgramData\PPM Console Host: the Ctrl+Alt+Del policy is not back to its recorded value, or the record could not be read.'
} elseif ($dataItem) {
  Remove-Item -LiteralPath $DataDir -Recurse -Force
}
$programItem = Get-Item -LiteralPath $ProgramDir -Force -ErrorAction SilentlyContinue
if ($programItem -and ($programItem.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
  # A link: remove the link itself, never what it points to.
  [IO.Directory]::Delete($ProgramDir, $false)
} elseif ($programItem) {
  Remove-Item -LiteralPath $ProgramDir -Recurse -Force
}

# Self-check.
$results = [ordered]@{}
$results['service gone'] = -not (Get-Service -Name $ServiceName -ErrorAction SilentlyContinue)
$results['firewall rule gone'] = -not (Get-NetFirewallRule -Name $RuleName -ErrorAction SilentlyContinue)
$results['tunnel service gone'] = -not (Get-Service -Name $TunnelServiceName -ErrorAction SilentlyContinue)
$results['tunnel firewall rules gone'] = ((Get-TunnelRulesPresent).Count -eq 0)
$results['program folder gone'] = -not (Test-Path -LiteralPath $ProgramDir)
$results['data folder gone'] = -not (Test-Path -LiteralPath $DataDir)
$results['no process of this install'] = $stopped -and -not (Get-CimInstance Win32_Process -Filter "Name = '$ExeName'" | Where-Object { $_.ExecutablePath -ieq $ExePath })
$results['install record readable (or absent)'] = $recordReadable
if ($sasRecorded) {
  $results['SoftwareSASGeneration restored'] = ((Get-SasPolicy).value -eq $expectedSas)
} elseif ($recordReadable) {
  $results['SoftwareSASGeneration untouched (no change recorded)'] = $true
} else {
  # Without a record nobody knows what the value was before; it is reported, never guessed.
  Write-Host ("SoftwareSASGeneration is now {0}; with no readable record, check it by hand." -f (Format-SasPolicy (Get-SasPolicy)))
  $results['SoftwareSASGeneration known (record readable)'] = $false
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
