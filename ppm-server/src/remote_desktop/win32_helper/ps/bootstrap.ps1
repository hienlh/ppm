$ErrorActionPreference = 'Stop'
function Read-Verified([string]$Path, [string]$Expected) {
  $bytes = [IO.File]::ReadAllBytes($Path)
  $sha = [Security.Cryptography.SHA256]::Create()
  $actual = ([BitConverter]::ToString($sha.ComputeHash($bytes))).Replace('-', '').ToLowerInvariant()
  if ($actual -ne $Expected) { throw 'payload changed' }
  return ,$bytes
}
try {
%%READS%%
} catch { exit %%EXIT_PAYLOAD_CHANGED%% }
try {
  . ([ScriptBlock]::Create((New-Object Text.UTF8Encoding($false)).GetString($%%SCRIPT_VAR%%)))
  exit %%EXIT_OK%%
} catch {
  # Which line failed, so a report from the field names the step and not only Windows' sentence.
  $message = $_.Exception.Message.Trim() + ' (line ' + $_.InvocationInfo.ScriptLineNumber + ': ' + ([string]$_.InvocationInfo.Line).Trim() + ')'
  try {
    $state = Join-Path $env:ProgramFiles 'PPM\RemoteDesktopHelper\state'
    $target = Join-Path $state 'install-result.json'
    $isLink = (Test-Path -LiteralPath $target) -and ((Get-Item -LiteralPath $target -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)
    if ((Test-Path -LiteralPath $state) -and -not $isLink) {
      $json = @{ ok = $false; message = $message; at = [DateTime]::UtcNow.ToString('o') } | ConvertTo-Json -Compress
      [IO.File]::WriteAllText($target, $json, (New-Object Text.UTF8Encoding($false)))
    }
  } catch { }
  exit %%EXIT_INSTALL_FAILED%%
}
