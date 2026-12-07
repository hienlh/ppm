# PPM Remote Desktop helper installer v%%VERSION%%. Runs elevated, from bytes the bootstrap verified.
%%PRELUDE%%
$UserSid = %%SID%%
Protect-HelperDir $InstallDir
if (-not (Test-Path -LiteralPath $StateDir)) { New-Item -ItemType Directory -Path $StateDir -Force | Out-Null }
Protect-HelperDir $InstallDir
$HelperPath = Join-Path $InstallDir 'helper.ps1'
Assert-NotReparse $HelperPath
[IO.File]::WriteAllBytes($HelperPath, $HelperBytes)
%%EXTRA%%
$service = New-Object -ComObject Schedule.Service
$service.Connect()
# The folder is made here, before any task: a clear error if the name is taken by a task.
$root = $service.GetFolder('\')
try { $null = $service.GetFolder($TaskPath.TrimEnd('\')) } catch { $null = $root.CreateFolder($TaskFolderName) }
foreach ($action in @(%%ACTIONS%%)) {
  $argument = '-NoProfile -NonInteractive -ExecutionPolicy Bypass -File "' + $HelperPath + '" -Action ' + $action
  $taskAction = New-ScheduledTaskAction -Execute $PowerShellExe -Argument $argument
  $principal = New-ScheduledTaskPrincipal -UserId 'S-1-5-18' -LogonType ServiceAccount -RunLevel Highest
  # StartWhenAvailable: the safety net's one-time trigger still runs if the PC slept through it.
  $settings = New-ScheduledTaskSettingsSet -MultipleInstances IgnoreNew -ExecutionTimeLimit (New-TimeSpan -Minutes 2) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable
  Register-ScheduledTask -TaskName $action -TaskPath $TaskPath -Action $taskAction -Principal $principal -Settings $settings -Force | Out-Null
  $sddl = %%SYSTEM_SDDL%%
  if (@(%%USER_ACTIONS%%) -contains $action) { $sddl = %%USER_SDDL%% }
  $service.GetFolder($TaskPath.TrimEnd('\')).GetTask($action).SetSecurityDescriptor($sddl, 0)
}
$record = @{ version = %%VERSION%%; userSid = $UserSid; actions = @(%%ACTIONS%%); installedAt = [DateTime]::UtcNow.ToString('o') } | ConvertTo-Json -Compress
Write-AsciiFile (Join-Path $StateDir 'install.json') $record
Write-AsciiFile (Join-Path $StateDir 'install-result.json') (@{ ok = $true; message = 'Installed.'; at = [DateTime]::UtcNow.ToString('o') } | ConvertTo-Json -Compress)
