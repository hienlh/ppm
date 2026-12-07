
function Invoke-DisplayOn {
  $devices = %%FIND_DEVICES%%
  if ($devices.Count -eq 0) { return @($false, %%NOT_INSTALLED%%) }
  # Not capped: turning on is the safe direction, and refusing it could leave a session that
  # was just brought to the console with no screen.
  # Safety net first (rescue-script.ts); no net, no change.
  Start-RescueWindow 'DisplayOn'
  foreach ($device in $devices) { Enable-PnpDevice -InstanceId $device.InstanceId -Confirm:$false }
  return @($true, 'The virtual display is on.')
}
