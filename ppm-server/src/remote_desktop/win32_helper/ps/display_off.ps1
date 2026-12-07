
function Invoke-DisplayOff {
  $devices = %%FIND_DEVICES%%
  if ($devices.Count -eq 0) { return @($false, %%NOT_INSTALLED%%) }
  if (Test-VirtualDisplayNeeded) { return @($false, %%KEPT_ON%%) }
  # A disabled device reports Status 'Error'; only switching off one that is on is a change.
  $on = @($devices | Where-Object { [string]$_.Status -ne 'Error' })
  if ($on.Count -eq 0) { return @($true, 'The virtual display is already off.') }
  $allowed = Test-ChangeAllowed 'display' %%DISPLAY_LIMIT%% %%SWITCHED%%
  if (-not $allowed[0]) { return @($false, $allowed[1]) }
  foreach ($device in $on) { Disable-PnpDevice -InstanceId $device.InstanceId -Confirm:$false }
  Add-Change 'display'
  return @($true, 'The virtual display is off.')
}
