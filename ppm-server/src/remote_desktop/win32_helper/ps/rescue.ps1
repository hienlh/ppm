
function Invoke-Rescue {
  $armed = Read-StateJson 'rescue.json'
  if (-not $armed) {
    Clear-RescueTrigger
    return @($true, 'Nothing was waiting: the last change was confirmed.')
  }
  # A run before the deadline (a clock change, an administrator starting it by hand) does nothing.
  if ([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() -lt ([long]$armed.deadlineMs - 30000)) {
    return @($true, 'Not due yet.')
  }
  $what = Set-ConsoleScreen
  Stop-RescueWindow
  return @($true, ('Safety net ran: ' + $armed.action + ' was not confirmed in time. ' + $what))
}
