
function Invoke-Tscon([int]$Id) {
  $tscon = Join-Path $env:SystemRoot 'System32\tscon.exe'
  if (-not (Test-Path -LiteralPath $tscon)) { return -1 }
  & $tscon $Id /dest:console | Out-Null
  return $LASTEXITCODE
}

function Invoke-Reattach {
  $mine = Get-UserSessions
  $disconnected = @($mine | Where-Object { $_.State -eq 4 })
  if ($disconnected.Count -eq 0) {
    if ($mine.Count -gt 0) { return @($true, 'The session is already connected.') }
    return @($false, 'No Windows session of the PPM user was found.')
  }
  if ($disconnected.Count -gt 1) { return @($false, 'The PPM user has more than one disconnected session; not choosing one.') }
  $id = $disconnected[0].Id
  $allowed = Test-ChangeAllowed 'reattach' %%REATTACH_LIMIT%% 'the session was brought back'
  if (-not $allowed[0]) { return @($false, $allowed[1]) }
  # The safety net goes up before the session moves: if it cannot, the session stays where it is.
  Start-RescueWindow 'Reattach'
  $code = Invoke-Tscon $id
  if ($code -ne 0) {
    Stop-RescueWindow
    if ($code -eq -1) { return @($false, 'tscon.exe is not available on this edition of Windows.') }
    return @($false, ('tscon failed with exit code ' + $code + ' for session ' + $id + '.'))
  }
  Add-Change 'reattach'
  return @($true, ('Session ' + $id + ' is back on the PC screen.'))
}
