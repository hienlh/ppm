
function Assert-NotReparse([string]$Path) {
  if (Test-Path -LiteralPath $Path) {
    $item = Get-Item -LiteralPath $Path -Force
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw ('refusing to write through a reparse point: ' + $Path) }
  }
}

function Write-StateFile([string]$Name, [string]$Text) {
  Assert-NotReparse $StateDir
  $target = Join-Path $StateDir $Name
  $tmp = $target + '.tmp'
  Assert-NotReparse $target; Assert-NotReparse $tmp
  [IO.File]::WriteAllText($tmp, $Text, (New-Object Text.UTF8Encoding($false)))
  Move-Item -LiteralPath $tmp -Destination $target -Force
}

function Read-StateJson([string]$Name) {
  $path = Join-Path $StateDir $Name
  if (-not (Test-Path -LiteralPath $path)) { return $null }
  try { return (Get-Content -LiteralPath $path -Raw | ConvertFrom-Json) } catch { return $null }
}

function Remove-StateFile([string]$Name) {
  Assert-NotReparse $StateDir
  $path = Join-Path $StateDir $Name
  Assert-NotReparse $path
  if (Test-Path -LiteralPath $path) { Remove-Item -LiteralPath $path -Force }
}
