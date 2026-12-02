<#
.SYNOPSIS
  Switches the spike service between Manual and Automatic start (step 9, the reboot test, has its
  own approval card). Run elevated.

.DESCRIPTION
  Automatic only for the reboot test: the install's expiry still stops the service from starting
  once it has passed. Set it back with -Mode Manual, or uninstall.ps1 removes the service anyway.
  Recorded in install-record.json.
#>
[CmdletBinding()]
param([Parameter(Mandatory)][ValidateSet('Manual', 'Automatic')][string]$Mode)
$ErrorActionPreference = 'Stop'

$ServiceName = 'PPMConsoleHostSpike'
$Record = Join-Path (Join-Path $env:ProgramFiles 'PPM Console Host Spike') 'install-record.json'

if (-not [Environment]::Is64BitProcess) { throw 'Run this from 64-bit PowerShell (32-bit PowerShell sees a different Program Files).' }
$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
  throw 'Run this from an elevated PowerShell.'
}
if (-not (Get-Service -Name $ServiceName -ErrorAction SilentlyContinue)) { throw 'The spike service is not installed.' }

$state = Get-Content -LiteralPath $Record -Raw | ConvertFrom-Json
$state.startMode = $Mode
$state | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $Record -Encoding UTF8
Set-Service -Name $ServiceName -StartupType $Mode
Write-Host ("{0} start type: {1}" -f $ServiceName, (Get-Service -Name $ServiceName).StartType)
