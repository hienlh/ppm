<#
.SYNOPSIS
  Tests the installer's viewer package check (Test-UiPackage) and copy (Copy-UiPackage).

.DESCRIPTION
  Read-only for the machine: every case runs in a fresh folder under the user's temp directory,
  which is removed afterwards, and the real viewer package in the repository is only read. No
  administrator, no service, nothing under Program Files. Exits 1 when a case fails.

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File native\ppm-console-host\tests\packaging\test-ui-package.ps1
  (It lives outside packaging\, which ships: every script there is one the installer may run.)
#>
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
. (Join-Path $here '..\..\packaging\windows\console-host-common.ps1')

$failures = 0
function Check([string]$Name, [bool]$Pass, [string]$Detail = '') {
  if (-not $Pass) { $script:failures++ }
  Write-Host ("  [{0}] {1}{2}" -f $(if ($Pass) { 'PASS' } else { 'FAIL' }), $Name, $(if ($Detail) { " - $Detail" } else { '' }))
}

# A small valid package: index.html and one script, with a manifest listing both by size and SHA-256.
function New-Package([string]$Tag, [string[]]$Listed = @('index.html', 'viewer-1.js')) {
  $dir = Join-Path ([IO.Path]::GetTempPath()) ("ppm-ui-test-{0}-{1}" -f $Tag, [guid]::NewGuid().ToString('N').Substring(0, 8))
  New-Item -ItemType Directory -Path $dir | Out-Null
  $files = @()
  foreach ($name in $Listed) {
    $path = Join-Path $dir $name
    [IO.File]::WriteAllText($path, "content of $name")
    $files += [ordered]@{ path = $name; size = (Get-Item -LiteralPath $path).Length; sha256 = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant() }
  }
  $manifest = [ordered]@{ name = 'ppm-console-ui'; version = '1.0.0'; minProtocol = 1; files = $files }
  [IO.File]::WriteAllText((Join-Path $dir 'manifest.json'), ($manifest | ConvertTo-Json -Depth 4))
  $dir
}
function Add-Signature([string]$Dir) { [IO.File]::WriteAllText((Join-Path $Dir $UiSignatureName), "untrusted comment: test`nRWQ`n") }

$made = @()
try {
  Write-Host 'Test-UiPackage'
  $d = New-Package 'plain'; $made += $d
  Check 'a package with no signature passes' (Test-UiPackage $d).ok

  $d = New-Package 'signed'; $made += $d; Add-Signature $d
  $r = Test-UiPackage $d
  Check 'the release signature beside the manifest is allowed' $r.ok ($r.problems -join '; ')

  $d = New-Package 'signed-extra'; $made += $d; Add-Signature $d; [IO.File]::WriteAllText((Join-Path $d 'extra.js'), 'x')
  $r = Test-UiPackage $d
  Check 'any other file beside the signature is still refused' ((-not $r.ok) -and (($r.problems -join ' ') -like '*extra.js is in the folder but not in the manifest*')) ($r.problems -join '; ')

  $d = New-Package 'other-name'; $made += $d; [IO.File]::WriteAllText((Join-Path $d 'index.html.minisig'), 'sig')
  Check 'a signature under another name is refused' (-not (Test-UiPackage $d).ok)

  $d = New-Package 'signature-folder'; $made += $d; New-Item -ItemType Directory -Path (Join-Path $d $UiSignatureName) | Out-Null
  Check 'a folder named like the signature is refused' (-not (Test-UiPackage $d).ok)

  $d = New-Package 'listed-signature-dot'; $made += $d; Add-Signature $d
  $mf = Join-Path $d 'manifest.json'; $mj = Get-Content -LiteralPath $mf -Raw | ConvertFrom-Json
  $sig = Get-Item -LiteralPath (Join-Path $d $UiSignatureName)
  $mj.files += [pscustomobject]@{ path = "$UiSignatureName."; size = $sig.Length; sha256 = (Get-FileHash -LiteralPath $sig.FullName -Algorithm SHA256).Hash.ToLowerInvariant() }
  [IO.File]::WriteAllText($mf, ($mj | ConvertTo-Json -Depth 4))
  $r = Test-UiPackage $d
  Check 'the signature listed with a trailing dot is refused' ((-not $r.ok) -and (($r.problems -join ' ') -like "*file name '$UiSignatureName.' is not allowed*")) ($r.problems -join '; ')

  $d = New-Package 'case-variant'; $made += $d; [IO.File]::WriteAllText((Join-Path $d 'MANIFEST.JSON.MINISIG'), 'sig')
  $r = Test-UiPackage $d
  # On a case-insensitive disk the name read back is the one written: only the exact spelling passes.
  Check 'the signature name in another case is refused' (-not $r.ok) ($r.problems -join '; ')

  $d = New-Package 'signature-junction'; $made += $d
  $target = Join-Path ([IO.Path]::GetTempPath()) ("ppm-ui-test-target-{0}" -f [guid]::NewGuid().ToString('N').Substring(0, 8)); New-Item -ItemType Directory -Path $target | Out-Null; $made += $target
  New-Item -ItemType Junction -Path (Join-Path $d $UiSignatureName) -Target $target | Out-Null
  Check 'a junction under the signature name is refused' (-not (Test-UiPackage $d).ok)

  $d = New-Package 'listed-signature' @('index.html', $UiSignatureName); $made += $d
  $r = Test-UiPackage $d
  Check 'a manifest that lists the signature as a page file is refused' ((-not $r.ok) -and (($r.problems -join ' ') -like "*file name '$UiSignatureName' is not allowed*")) ($r.problems -join '; ')

  Write-Host 'Copy-UiPackage'
  $src = New-Package 'copy-source'; $made += $src; Add-Signature $src
  $dst = Join-Path ([IO.Path]::GetTempPath()) ("ppm-ui-test-copy-{0}" -f [guid]::NewGuid().ToString('N').Substring(0, 8)); $made += $dst
  Copy-UiPackage $src $dst
  Check 'the signature is not copied into the installed folder' (-not (Test-Path -LiteralPath (Join-Path $dst $UiSignatureName)))
  Check 'the copied folder passes on its own' (Test-UiPackage $dst).ok

  Write-Host 'The viewer package in the repository'
  $repoUi = Join-Path $here '..\..\ui'
  if (Test-Path -LiteralPath (Join-Path $repoUi 'manifest.json')) {
    $r = Test-UiPackage $repoUi
    Check "native/ppm-console-host/ui passes as released (signature included: $(Test-Path -LiteralPath (Join-Path $repoUi $UiSignatureName)))" $r.ok ($r.problems -join '; ')
  } else {
    Write-Host '  (no viewer package in this checkout; skipped)'
  }
} finally {
  # Junctions first, removed as links (never followed), then the folders.
  foreach ($m in $made) {
    if (Test-Path -LiteralPath $m) {
      Get-ChildItem -LiteralPath $m -Force -ErrorAction SilentlyContinue | Where-Object { $_.Attributes -band [IO.FileAttributes]::ReparsePoint } | ForEach-Object { [IO.Directory]::Delete($_.FullName) }
    }
  }
  foreach ($m in $made) { if (Test-Path -LiteralPath $m) { Remove-Item -LiteralPath $m -Recurse -Force } }
}

if ($failures) { Write-Host "`n$failures check(s) FAILED"; exit 1 }
Write-Host "`nall checks passed"
