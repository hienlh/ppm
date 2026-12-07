
%%GUARDS%%
# --- Virtual display driver %%VDD_VERSION%% ---
$Pnputil = Join-Path $env:SystemRoot 'System32\pnputil.exe'
$VddDir = Join-Path $InstallDir 'vdd'
$VddDriverDir = Join-Path $VddDir %%ZIP_FOLDER%%
$VddSettingsDir = Join-Path $VddDir 'settings'
$VddPreexisting = (%%FIND_DEVICES%%).Count -gt 0
# A device left by an earlier PPM install (one that stopped part way, say) is PPM's own, not the
# user's: only a device with no record of PPM adding it counts as theirs.
$vddRecordPath = Join-Path $StateDir 'vdd.json'
if ($VddPreexisting -and (Test-Path -LiteralPath $vddRecordPath)) {
  $previous = Get-Content -LiteralPath $vddRecordPath -Raw | ConvertFrom-Json
  if ($previous -and -not $previous.preexisting) { $VddPreexisting = $false }
}

$legacy = Join-Path $env:SystemDrive 'VirtualDisplayDriver'
if (Test-Path -LiteralPath $legacy) {
  $ownerSid = (Get-Acl -LiteralPath $legacy).GetOwner([Security.Principal.SecurityIdentifier]).Value
  if ($ownerSid -ne 'S-1-5-32-544' -and $ownerSid -ne 'S-1-5-18') {
    throw ($legacy + ' exists and is not owned by Administrators; the driver could read settings from it. Remove it and install again.')
  }
}

Assert-NotReparse $VddDir
if (Test-Path -LiteralPath $VddDir) { Remove-Item -LiteralPath $VddDir -Recurse -Force }
New-Item -ItemType Directory -Path $VddDir -Force | Out-Null
$zipPath = Join-Path $VddDir 'vdd.zip'
[IO.File]::WriteAllBytes($zipPath, $VddZipBytes)
Expand-Archive -LiteralPath $zipPath -DestinationPath $VddDir -Force

$expected = @{ %%EXPECTED%% }
$present = @(Get-ChildItem -LiteralPath $VddDriverDir -Force)
if ($present.Count -ne $expected.Count) { throw 'The driver archive does not hold exactly the expected files.' }
foreach ($name in $expected.Keys) {
  $file = Join-Path $VddDriverDir $name
  Assert-NotReparse $file
  $hash = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($hash -ne $expected[$name]) { throw ('Driver file does not match its pinned hash: ' + $name) }
}
foreach ($name in @(%%SIGNED%%)) {
  $signature = Get-AuthenticodeSignature -LiteralPath (Join-Path $VddDriverDir $name)
  if ($signature.Status -ne 'Valid') { throw ('Driver signature is not valid: ' + $name + ' (' + $signature.Status + ')') }
  if ($signature.SignerCertificate.Subject -ne %%SIGNER%%) {
    throw ('Driver signed by an unexpected publisher: ' + $signature.SignerCertificate.Subject)
  }
}

New-Item -ItemType Directory -Path $VddSettingsDir -Force | Out-Null
Copy-Item -LiteralPath (Join-Path $VddDriverDir 'vdd_settings.xml') -Destination (Join-Path $VddSettingsDir 'vdd_settings.xml') -Force
if (-not (Test-Path %%SETTINGS_KEY%%)) { New-Item -Path %%SETTINGS_KEY%% -Force | Out-Null }
Set-ItemProperty -Path %%SETTINGS_KEY%% -Name 'VDDPATH' -Value $VddSettingsDir

$inf = Join-Path $VddDriverDir %%INF%%
& $Pnputil /add-driver $inf | Out-Null
if (@(0, 259, 3010) -notcontains $LASTEXITCODE) { throw ('pnputil could not add the driver (exit ' + $LASTEXITCODE + ')') }
if (-not $VddPreexisting) {
  if ((%%FIND_DEVICES%%).Count -eq 0) {
%%CREATE_DEVICE%%
    [PpmRootDevice]::Create(%%HARDWARE_ID%%, $inf, 'Display', %%CLASS_GUID%%)
  }
  if ((%%FIND_DEVICES%%).Count -eq 0) { throw 'The virtual display device was not created.' }
  $null = Disable-NewVirtualDisplay
}
Write-AsciiFile (Join-Path $StateDir 'vdd.json') (@{ version = %%VDD_VERSION_Q%%; preexisting = $VddPreexisting } | ConvertTo-Json -Compress)
