
%%WTS%%
%%SAFETY%%
# A device just created by the installer: off, unless it may be the console session's only screen.
function Disable-NewVirtualDisplay {
  if (Test-VirtualDisplayNeeded) { return $false }
  foreach ($device in %%FIND_DEVICES%%) { Disable-PnpDevice -InstanceId $device.InstanceId -Confirm:$false }
  return $true
}

# Removing a device that is on takes the screen away: refuse, before anything is removed, when it
# may be the console session's only one. A disabled device reports Status 'Error'.
function Assert-VirtualDisplayRemovable {
  $on = @(%%FIND_DEVICES%% | Where-Object { [string]$_.Status -ne 'Error' })
  if ($on.Count -gt 0 -and (Test-VirtualDisplayNeeded)) {
    throw %%NOT_REMOVED%%
  }
}
