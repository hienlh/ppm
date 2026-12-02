<#
.SYNOPSIS
  Lets services send Ctrl+Alt+Del (step 8 of the spike, its own approval card). Run elevated.

.DESCRIPTION
  Sets HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System\SoftwareSASGeneration = 1
  (services may generate the secure attention sequence). Records the previous value, or that there
  was none, in install-record.json first; uninstall.ps1 puts it back. Refuses to run twice so the
  recorded "previous" value is always the real original.
#>
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'

$InstallDir = Join-Path $env:ProgramFiles 'PPM Console Host Spike'
$Record = Join-Path $InstallDir 'install-record.json'
$PolicyKey = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System'

if (-not [Environment]::Is64BitProcess) { throw 'Run this from 64-bit PowerShell (32-bit PowerShell sees a different Program Files).' }
$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
  throw 'Run this from an elevated PowerShell.'
}
if (-not (Test-Path -LiteralPath $Record)) { throw 'The spike is not installed (no install-record.json).' }
$state = Get-Content -LiteralPath $Record -Raw | ConvertFrom-Json
if ($state.sasPolicy) { throw 'Already recorded a SoftwareSASGeneration change; run uninstall.ps1 to restore it first.' }

$props = Get-ItemProperty -Path $PolicyKey -ErrorAction SilentlyContinue
$existed = $null -ne $props.SoftwareSASGeneration
$previous = if ($existed) { [int]$props.SoftwareSASGeneration } else { $null }
$state | Add-Member -NotePropertyName sasPolicy -NotePropertyValue ([ordered]@{ existed = $existed; previous = $previous }) -Force
$state | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $Record -Encoding UTF8

Set-ItemProperty -Path $PolicyKey -Name 'SoftwareSASGeneration' -Value 1 -Type DWord
Write-Host ("SoftwareSASGeneration: {0} -> 1. uninstall.ps1 restores it." -f $(if ($existed) { $previous } else { '(absent)' }))
