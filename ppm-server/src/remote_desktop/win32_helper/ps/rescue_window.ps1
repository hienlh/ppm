
$RescueMinutes = %%RESCUE_MINUTES%%

function Update-RescueTask([scriptblock]$Change) {
  $service = New-Object -ComObject Schedule.Service
  $service.Connect()
  $folder = $service.GetFolder('\%%TASK_FOLDER_NAME%%')
  $task = $folder.GetTask('Rescue')
  $definition = $task.Definition
  & $Change $definition
  # 4 = DACL: the task keeps exactly who may read and run it.
  $sddl = $task.GetSecurityDescriptor(4)
  # 4 = TASK_UPDATE, 5 = TASK_LOGON_SERVICE_ACCOUNT.
  $null = $folder.RegisterTaskDefinition('Rescue', $definition, 4, 'S-1-5-18', $null, 5, $sddl)
}

function Set-RescueTrigger([DateTime]$At) {
  $start = $At.ToString('s')
  Update-RescueTask ({
    param($definition)
    $definition.Triggers.Clear()
    $trigger = $definition.Triggers.Create(1)
    $trigger.StartBoundary = $start
    $definition.Settings.StartWhenAvailable = $true
  }.GetNewClosure())
}

function Clear-RescueTrigger { Update-RescueTask { param($definition) $definition.Triggers.Clear() } }

function Start-RescueWindow([string]$For) {
  $now = [DateTimeOffset]::Now
  $deadline = $now.AddMinutes($RescueMinutes)
  Set-RescueTrigger $deadline.LocalDateTime
  Write-StateFile 'rescue.json' (@{ action = $For; armedMs = $now.ToUnixTimeMilliseconds(); deadlineMs = $deadline.ToUnixTimeMilliseconds() } | ConvertTo-Json -Compress)
}

function Stop-RescueWindow {
  Clear-RescueTrigger
  Remove-StateFile 'rescue.json'
}

# What Confirm and Rescue both do before taking the net down: a session signed in at a PC with no
# monitor of its own gets the virtual display. Turning it on is never capped.
function Set-ConsoleScreen {
  if (-not (Test-VirtualDisplayNeeded)) { return 'The session at this PC has a screen.' }
  $devices = %%FIND_DEVICES%%
  if ($devices.Count -eq 0) { return 'No virtual display driver to turn on.' }
  foreach ($device in $devices) { Enable-PnpDevice -InstanceId $device.InstanceId -Confirm:$false }
  return 'Turned the virtual display on for the session at this PC.'
}
