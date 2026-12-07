
# Reaching PPM says nothing about the console's screen: a session moved to the console of a PC
# with no monitor and the display off still serves PPM. So confirming first does what the net
# would have done, then takes the net down.
function Invoke-Confirm {
  $armed = Read-StateJson 'rescue.json'
  $what = Set-ConsoleScreen
  Stop-RescueWindow
  if (-not $armed) { return @($true, ('Nothing was waiting for confirmation. ' + $what)) }
  return @($true, ('Confirmed. The safety net for ' + $armed.action + ' is off. ' + $what))
}
