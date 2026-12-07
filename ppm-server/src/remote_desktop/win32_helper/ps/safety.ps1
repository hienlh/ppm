
function Get-ConsoleUserSession { return [PpmWts]::ConsoleUserSession() }

# Monitors Windows says are in use right now, by instance id (WMI names them '<instance id>_0').
# The class answers 'Not supported' when no monitor is attached at all: that is an empty list.
function Get-ActiveMonitorIds {
  $ids = @()
  foreach ($m in @(Get-CimInstance -Namespace 'root\wmi' -ClassName 'WmiMonitorBasicDisplayParams' -ErrorAction SilentlyContinue)) {
    if ($m.Active) { $ids += (([string]$m.InstanceName) -replace '_[0-9]+$', '').ToUpperInvariant() }
  }
  return ,$ids
}

# An allow-list, not a deny-list: only a monitor hanging off a PCI device (the GPU) counts. Other
# virtual displays (Parsec, SudoVDA, usbmmidd...) sit under ROOT or SWD and vanish when their own
# stream ends. It must also be present and active: a monitor unplugged long ago keeps a device
# entry with a GPU parent, and a closed laptop lid leaves the panel present but not in use.
function Get-HardwareMonitorCount {
  $active = Get-ActiveMonitorIds
  $count = 0
  foreach ($monitor in @(Get-PnpDevice -Class Monitor -PresentOnly -ErrorAction SilentlyContinue)) {
    $parent = [string](Get-PnpDeviceProperty -InstanceId $monitor.InstanceId -KeyName 'DEVPKEY_Device_Parent' -ErrorAction SilentlyContinue).Data
    if (-not $parent.ToUpperInvariant().StartsWith('PCI\')) { continue }
    if ($active -notcontains ([string]$monitor.InstanceId).ToUpperInvariant()) { continue }
    $count++
  }
  return $count
}

# True when turning the virtual display off would leave the session at the console with no screen.
function Test-VirtualDisplayNeeded {
  if ((Get-ConsoleUserSession) -lt 0) { return $false }
  return ((Get-HardwareMonitorCount) -eq 0)
}
