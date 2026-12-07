
$ErrorActionPreference = 'Stop'
$InstallDir = Join-Path $env:ProgramFiles 'PPM\RemoteDesktopHelper'
$StateDir = Join-Path $InstallDir 'state'
$PowerShellExe = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
$Icacls = Join-Path $env:SystemRoot 'System32\icacls.exe'
$TaskFolderName = '%%TASK_FOLDER_NAME%%'
$TaskPath = '\' + $TaskFolderName + '\'

function Assert-NotReparse([string]$Path) {
  if (Test-Path -LiteralPath $Path) {
    $item = Get-Item -LiteralPath $Path -Force
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw ('refusing: ' + $Path + ' is a reparse point') }
  }
}

function Protect-HelperDir([string]$Path) {
  Assert-NotReparse $Path
  if (-not (Test-Path -LiteralPath $Path)) { New-Item -ItemType Directory -Path $Path -Force | Out-Null }
  & $Icacls $Path /setowner '*S-1-5-32-544' /T /C /Q | Out-Null
  # The folder's own ACL only: (OI)(CI) grants pushed onto files with /T leave each existing file
  # with an EMPTY ACL (icacls still exits 0), which locked a reinstall out of its own files.
  & $Icacls $Path /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-32-545:(OI)(CI)RX' /Q | Out-Null
  if ($LASTEXITCODE -ne 0) { throw ('icacls failed on ' + $Path) }
  # Everything already inside goes back to inheriting exactly that.
  if (@(Get-ChildItem -LiteralPath $Path -Force).Count -gt 0) {
    & $Icacls (Join-Path $Path '*') /reset /T /C /Q | Out-Null
    if ($LASTEXITCODE -ne 0) { throw ('icacls could not reset the files in ' + $Path) }
  }
}

function Write-AsciiFile([string]$Path, [string]$Text) {
  Assert-NotReparse $Path
  [IO.File]::WriteAllText($Path, $Text, (New-Object Text.UTF8Encoding($false)))
}
