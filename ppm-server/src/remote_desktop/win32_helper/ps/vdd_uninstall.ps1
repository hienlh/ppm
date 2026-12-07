
%%GUARDS%%
# --- Virtual display driver: removed only if PPM added it ---
$Pnputil = Join-Path $env:SystemRoot 'System32\pnputil.exe'
$vddRecord = $null
$vddRecordPath = Join-Path $StateDir 'vdd.json'
if (Test-Path -LiteralPath $vddRecordPath) { $vddRecord = Get-Content -LiteralPath $vddRecordPath -Raw | ConvertFrom-Json }
if ($vddRecord -and -not $vddRecord.preexisting) {
  Assert-VirtualDisplayRemovable
  $infs =@(Get-CimInstance Win32_PnPSignedDriver -ErrorAction SilentlyContinue | Where-Object { $_.HardWareID -eq %%HARDWARE_ID%% } | ForEach-Object { $_.InfName } | Sort-Object -Unique)
  foreach ($device in %%FIND_DEVICES%%) { & $Pnputil /remove-device $device.InstanceId | Out-Null }
  foreach ($inf in $infs) { if ($inf -match '^oem[0-9]+[.]inf$') { & $Pnputil /delete-driver $inf /uninstall /force | Out-Null } }
  if (Test-Path %%SETTINGS_KEY%%) { Remove-ItemProperty -Path %%SETTINGS_KEY%% -Name 'VDDPATH' -ErrorAction SilentlyContinue }
}
