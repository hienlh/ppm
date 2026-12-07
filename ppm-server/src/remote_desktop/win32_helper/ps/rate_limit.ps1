
$RateWindowMs = %%RATE_WINDOW%% * 60000

function Get-RecentChanges([string]$Group) {
  $log = Read-StateJson 'recent-changes.json'
  $now = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
  $cutoff = $now - $RateWindowMs
  if (-not $log -or -not $log.$Group) { return ,@() }
  # Entries from the future (the clock was set back) are dropped, or they would count for ever.
  return ,@($log.$Group | ForEach-Object { [long]$_ } | Where-Object { $_ -ge $cutoff -and $_ -le ($now + 60000) })
}

# @($allowed, $message): the message says what to do instead when it is not allowed.
function Test-ChangeAllowed([string]$Group, [int]$Max, [string]$What) {
  $recent = Get-RecentChanges $Group
  if ($recent.Count -lt $Max) { return @($true, '') }
  return @($false, ('Refused: ' + $What + ' ' + $recent.Count + ' times in the last %%RATE_WINDOW%% minutes already. Wait a while, or do it at the PC itself.'))
}

function Add-Change([string]$Group) {
  $now = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
  $out = @{}
  foreach ($g in @(%%GROUPS%%)) {
    # Plain assignment, not @(...): the function hands back one array object, and wrapping that
    # in @() again would nest it.
    $kept = Get-RecentChanges $g
    if ($g -eq $Group) { $kept += $now }
    $out[$g] = $kept
  }
  Write-StateFile 'recent-changes.json' ($out | ConvertTo-Json -Compress)
}
