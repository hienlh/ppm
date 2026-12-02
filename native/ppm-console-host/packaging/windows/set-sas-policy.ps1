<#
.SYNOPSIS
  Lets the PPM Console Host service send Ctrl+Alt+Del, or (-Restore) puts the setting back as it
  was. A step of its own, after install.ps1. Run from an elevated 64-bit PowerShell.

.DESCRIPTION
  Sets HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System\SoftwareSASGeneration = 1
  (services may generate the secure attention sequence). The previous value, or that there was
  none, is written to install-record.json first, and it refuses to run twice, so the recorded
  value is always the original. -Restore puts that value back and clears the record entry;
  uninstall.ps1 does the same.

  -CheckOnly shows what would change (no administrator needed) and changes nothing.
#>
[CmdletBinding()]
param([switch]$Restore, [switch]$CheckOnly)
$ErrorActionPreference = 'Stop'
. (Join-Path (Split-Path -Parent $MyInvocation.MyCommand.Path) 'console-host-common.ps1')

Assert-64Bit
$now = Get-SasPolicy
if ($CheckOnly) {
  Write-Host 'Check only: nothing will be changed.'
  Write-Host ("  SoftwareSASGeneration now: {0}" -f (Format-SasPolicy $now))
  Write-Host ("  installed: {0}" -f [bool](Get-Service -Name $ServiceName -ErrorAction SilentlyContinue))
  exit 0
}
Assert-Elevated
if (-not (Test-Path -LiteralPath $Record)) { throw 'PPM Console Host is not installed (no install-record.json); run install.ps1 first.' }
if (-not (Test-TrustedFolder $DataDir)) { throw "$DataDir was not made by the installer; nothing in it is used." }
$state = Get-Content -LiteralPath $Record -Raw | ConvertFrom-Json

function Save-State { $state | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $Record -Encoding UTF8 }

if ($Restore) {
  if (-not $state.sasPolicy) { throw 'No Ctrl+Alt+Del change is recorded; nothing to put back.' }
  if ($state.sasPolicy.existed) {
    Set-ItemProperty -Path $PolicyKey -Name 'SoftwareSASGeneration' -Value ([int]$state.sasPolicy.previous) -Type DWord
  } else {
    Remove-ItemProperty -Path $PolicyKey -Name 'SoftwareSASGeneration' -ErrorAction SilentlyContinue
  }
  $after = Get-SasPolicy
  $ok = if ($state.sasPolicy.existed) { $after.value -eq [int]$state.sasPolicy.previous } else { -not $after.existed }
  if (-not $ok) { throw ("SoftwareSASGeneration is {0}, not the recorded {1}; the record is kept." -f (Format-SasPolicy $after), $(if ($state.sasPolicy.existed) { $state.sasPolicy.previous } else { '(absent)' })) }
  $state.sasPolicy = $null
  Save-State
  Write-Host ("SoftwareSASGeneration put back: {0}." -f (Format-SasPolicy $after))
  exit 0
}

if ($state.sasPolicy) { throw 'A Ctrl+Alt+Del change is already recorded; run set-sas-policy.ps1 -Restore first.' }
$state | Add-Member -NotePropertyName sasPolicy -NotePropertyValue ([ordered]@{ existed = $now.existed; previous = $now.value }) -Force
Save-State
Set-ItemProperty -Path $PolicyKey -Name 'SoftwareSASGeneration' -Value 1 -Type DWord
Write-Host ("SoftwareSASGeneration: {0} -> 1. Undo: set-sas-policy.ps1 -Restore (uninstall.ps1 also puts it back)." -f (Format-SasPolicy $now))
