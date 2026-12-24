# The Console Host viewer package as a part of a Windows release folder's in-app swap (ops/release_upgrade.rs), on real
# NTFS with the supervisor doing the swap. Not run by any gate: copy to the Windows test VM and run it there by hand.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File viewer-swap.ps1 -Old C:\Users\ppm\pkg-a -New C:\Users\ppm\pkg-b
#
# -Old and -New are two unpacked win32-x64 platform packages (`npm pack` of @hienlh/ppm-win32-x64, `package/` folder),
# each with ppm.exe, ppm-walk.exe, app\, web\ and console-host\ui\ (two release builds: `release_folder` refuses a
# debug build). The folder is laid out as if New had been installed over Old, so `ppm upgrade --rollback` stages Old
# (`stage_previous`) and the supervisor swaps it in; that is the same exchange an upgrade from npm makes, without a
# registry. The staging-time signature check of a downloaded viewer is not Windows-specific (plain file reads) and is
# covered by `cargo test -p ppm-server release_upgrade::viewer_package`.
#
# Cases:
#   A. a file of the live viewer held open with no sharing: the swap cannot move console-host\, the last part, so every
#      part already exchanged goes back. The folder is New, whole, nothing owed (.upgrade-broken.json absent).
#   B. the same command with nothing held: Old is live, its viewer with it; New and New's viewer are the previous build.
#   C. back to New, then Old laid out again without console-host\: going back leaves New's viewer in the folder.
param(
    [Parameter(Mandatory)] [string]$Old,
    [Parameter(Mandatory)] [string]$New,
    [string]$Root = 'C:\Users\ppm\p396viewer',
    [int]$Port = 8972
)
$ErrorActionPreference = 'Stop'
$bin = Join-Path $Root 'bin'
$data = Join-Path $Root 'home'
$env:PPM_RS_HOME = $data
$script:failed = 0
function Check([bool]$ok, [string]$what) {
    if ($ok) { "ok   $what" } else { "FAIL $what"; $script:failed++ }
}
function Version-Of([string]$exe) { ((& $exe --version) -join ' ').Trim() }
function Tag-Of([string]$folder) {
    $f = Join-Path $folder 'console-host\vm-tag.txt'
    if (Test-Path $f) { (Get-Content $f -Raw).Trim() } else { $null }
}
function Copy-Build([string]$from, [string]$to, [string]$tag, [switch]$NoViewer) {
    New-Item -ItemType Directory -Force $to | Out-Null
    foreach ($p in 'ppm.exe', 'ppm-walk.exe', 'app', 'web') { Copy-Item -Recurse -Force (Join-Path $from $p) $to }
    if (-not $NoViewer) {
        Copy-Item -Recurse -Force (Join-Path $from 'console-host') $to
        # Beside ui\, so the signed package itself is untouched: only tells the two builds' viewers apart.
        Set-Content -Path (Join-Path $to 'console-host\vm-tag.txt') -Value $tag -Encoding ascii
    }
}
function Wait-Healthy([int]$seconds) {
    for ($i = 0; $i -lt $seconds * 2; $i++) {
        try { if ((Invoke-WebRequest -UseBasicParsing "http://127.0.0.1:$Port/api/health").StatusCode -eq 200) { return $true } } catch {}
        Start-Sleep -Milliseconds 500
    }
    $false
}
function Wait-StageGone([int]$seconds) {
    for ($i = 0; $i -lt $seconds * 2; $i++) {
        if (-not (Test-Path (Join-Path $bin '.upgrade-stage'))) { return $true }
        Start-Sleep -Milliseconds 500
    }
    $false
}
function Lay-Out([switch]$OldWithoutViewer) {
    & (Join-Path $bin 'ppm.exe') stop 2>$null | Out-Null
    Remove-Item -Recurse -Force $Root -ErrorAction SilentlyContinue
    Copy-Build $New $bin 'new'
    Copy-Build $Old (Join-Path $bin '.upgrade-prev-vmtest') 'old' -NoViewer:$OldWithoutViewer
    # The folder belongs to this scratch home (install_parts::MARKER), and names Old as the build to go back to.
    @{ home = $data } | ConvertTo-Json | Set-Content -Path (Join-Path $bin '.ppm-install') -Encoding ascii
    @{ dir = '.upgrade-prev-vmtest'; version = $script:oldVersion } | ConvertTo-Json | Set-Content -Path (Join-Path $bin '.upgrade-prev.json') -Encoding ascii
    New-Item -ItemType Directory -Force $data | Out-Null
    & (Join-Path $bin 'ppm.exe') config set port $Port | Out-Null
    & (Join-Path $bin 'ppm.exe') start | Out-Null
    Check (Wait-Healthy 60) 'PPM serves from the laid-out folder'
}

$script:oldVersion = Version-Of (Join-Path $Old 'ppm.exe')
$newVersion = Version-Of (Join-Path $New 'ppm.exe')
"Old: $script:oldVersion  New: $newVersion"
Check ($script:oldVersion -ne $newVersion) 'the two packages are different versions'

# A. A held viewer file: nothing changes.
Lay-Out
$held = Join-Path $bin 'console-host\ui\index.html'
$holder = Start-Process powershell -WindowStyle Hidden -PassThru -ArgumentList '-NoProfile', '-Command',
    "`$s = [IO.File]::Open('$held', 'Open', 'Read', 'None'); Start-Sleep -Seconds 90; `$s.Dispose()"
Start-Sleep -Seconds 2
& (Join-Path $bin 'ppm.exe') upgrade --rollback | Out-Host
Check (Wait-StageGone 120) 'A: the supervisor took the stage'
Check (Wait-Healthy 60) 'A: PPM serves again'
Check ((Version-Of (Join-Path $bin 'ppm.exe')) -eq $newVersion) 'A: the live ppm.exe is still New'
Check ((Tag-Of $bin) -eq 'new') 'A: the live viewer is still New''s'
Check (-not (Test-Path (Join-Path $bin '.upgrade-broken.json'))) 'A: nothing is owed'
Check ((Tag-Of (Join-Path $bin '.upgrade-prev-vmtest')) -eq 'old') 'A: Old is still there to go back to'
Stop-Process -Id $holder.Id -Force -ErrorAction SilentlyContinue

# B. Nothing held: Old goes in, viewer included.
Start-Sleep -Seconds 2
& (Join-Path $bin 'ppm.exe') upgrade --rollback | Out-Host
Check (Wait-StageGone 120) 'B: the supervisor took the stage'
Check (Wait-Healthy 60) 'B: PPM serves again'
Check ((Version-Of (Join-Path $bin 'ppm.exe')) -eq $script:oldVersion) 'B: the live ppm.exe is Old'
Check ((Tag-Of $bin) -eq 'old') 'B: the live viewer is Old''s'
Check (Test-Path (Join-Path $bin 'console-host\ui\manifest.json.minisig')) 'B: the live viewer keeps its signature'
$prev = (Get-Content (Join-Path $bin '.upgrade-prev.json') -Raw | ConvertFrom-Json).dir
Check ((Tag-Of (Join-Path $bin $prev)) -eq 'new') 'B: New''s viewer is kept with the previous build'

# C. Going back to a build that carries no viewer leaves the folder's own.
Lay-Out -OldWithoutViewer
& (Join-Path $bin 'ppm.exe') upgrade --rollback | Out-Host
Check (Wait-StageGone 120) 'C: the supervisor took the stage'
Check (Wait-Healthy 60) 'C: PPM serves again'
Check ((Version-Of (Join-Path $bin 'ppm.exe')) -eq $script:oldVersion) 'C: the live ppm.exe is Old'
Check ((Tag-Of $bin) -eq 'new') 'C: the folder keeps New''s viewer'

& (Join-Path $bin 'ppm.exe') stop | Out-Null
if ($script:failed) { "$script:failed check(s) failed"; exit 1 }
'all checks passed'
