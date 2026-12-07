# PPM Remote Desktop helper uninstaller v%%VERSION%%.
%%PRELUDE%%
# The driver first: it may refuse (its device can be the only screen of the session at the PC),
# and a refusal must leave the helper whole, not half removed.
%%EXTRA%%
foreach ($action in @(%%ACTIONS%%)) {
  Unregister-ScheduledTask -TaskName $action -TaskPath $TaskPath -Confirm:$false -ErrorAction SilentlyContinue
}
try {
  $service = New-Object -ComObject Schedule.Service
  $service.Connect()
  # Only the helper's own folder, by its full name. Never anything called PPM: that is the
  # autostart task of the PPM running this.
  $service.GetFolder('\').DeleteFolder($TaskFolderName, 0)
} catch { }
Assert-NotReparse $InstallDir
if (Test-Path -LiteralPath $InstallDir) { Remove-Item -LiteralPath $InstallDir -Recurse -Force }
