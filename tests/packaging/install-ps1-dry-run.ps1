# scripts/install.ps1 against a fake npm registry on loopback, with stand-ins for `bun`, `npm` and `ppm` first on PATH:
# it never reaches the real registry, installs nothing and never sees a real `ppm` or `bun`. Checks which version and
# which command the script picks, including the Windows switch (a version with a win32 package installs; one without
# falls back until it has one).
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File tests\packaging\install-ps1-dry-run.ps1
#
# Needs Windows PowerShell and bun (the fake registry, tests/packaging/install-fake-registry.mjs, runs under it).
$ErrorActionPreference = "Stop"
$repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$script = "$repo\scripts\install.ps1"
$scratch = Join-Path ([IO.Path]::GetTempPath()) ("ppm-install-ps1-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $scratch, "$scratch\stubs" | Out-Null
$fails = 0
function Fail([string]$Message) { $script:fails++; Write-Host "FAIL: $Message" -ForegroundColor Red }

# 0.28.0 is a Rust build without win32-x64 (what a release looks like before its Windows package is published);
# 0.28.1 and the beta have it.
@'
{ "tags": { "latest": "0.28.0", "next": "0.28.1-beta.1" },
  "versions": {
    "0.28.0": ["linux-x64", "darwin-arm64", "darwin-x64"],
    "0.28.1": ["linux-x64", "darwin-arm64", "darwin-x64", "win32-x64"],
    "0.28.1-beta.1": ["linux-x64", "darwin-arm64", "darwin-x64", "win32-x64"],
    "0.27.4": [], "0.27.2": []
  } }
'@ | Set-Content -Encoding ascii "$scratch\fixture.json"

$bunReal = (Get-Command bun).Source
$registryProc = Start-Process -FilePath $bunReal -PassThru -WindowStyle Hidden `
    -ArgumentList @("`"$repo\tests\packaging\install-fake-registry.mjs`"", "`"$scratch\fixture.json`"", "`"$scratch\port`"") `
    -RedirectStandardOutput "$scratch\registry.log" -RedirectStandardError "$scratch\registry.err"
try {
    for ($i = 0; $i -lt 100 -and -not (Test-Path "$scratch\port"); $i++) { Start-Sleep -Milliseconds 100 }
    if (-not (Test-Path "$scratch\port") -or -not (Get-Content "$scratch\port")) { throw "the fake registry did not start: $(Get-Content "$scratch\registry.err" -Raw)" }
    $registry = "http://127.0.0.1:$((Get-Content "$scratch\port" -Raw).Trim())"

    # Stand-ins: each records its arguments in %CALLS%
    Set-Content -Encoding ascii "$scratch\stubs\bun.cmd" @'
@echo off
if "%1"=="--version" goto version
if "%1"=="pm" (echo C:\fake\bun\bin& exit /b 0)
echo bun %*>>"%CALLS%"
exit /b 0
:version
if "%FAKE_BUN_VERSION%"=="" (echo 1.4.4) else (echo %FAKE_BUN_VERSION%)
'@
    Set-Content -Encoding ascii "$scratch\stubs\npm.cmd" "@echo off`r`necho npm %*>>`"%CALLS%`""
    $ppmStub = "$scratch\stubs\ppm.cmd"

    $envNames = "PPM_CHANNEL", "PPM_VERSION", "PPM_INSTALLER", "PPM_FALLBACK_VERSION", "PPM_DRY_RUN", "PPM_NPM_REGISTRY",
        "FAKE_BUN_VERSION", "PROCESSOR_ARCHITECTURE", "PROCESSOR_ARCHITEW6432", "PATH", "CALLS"
    $powershell = "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe"

    # Run the script once with the given environment; returns the output (both streams), the exit code and the calls.
    function Invoke-Case([hashtable]$Vars = @{}, [string[]]$ScriptArgs = @()) {
        $saved = @{}; foreach ($n in $envNames) { $saved[$n] = [Environment]::GetEnvironmentVariable($n) }
        try {
            [IO.File]::WriteAllText("$scratch\calls", "")
            $env:PATH = "$scratch\stubs;$env:SystemRoot\System32"
            $env:PPM_NPM_REGISTRY = $registry; $env:CALLS = "$scratch\calls"
            foreach ($n in "PPM_CHANNEL", "PPM_VERSION", "PPM_INSTALLER", "PPM_FALLBACK_VERSION", "PPM_DRY_RUN", "FAKE_BUN_VERSION", "PROCESSOR_ARCHITEW6432") {
                [Environment]::SetEnvironmentVariable($n, $null)
            }
            foreach ($k in $Vars.Keys) { [Environment]::SetEnvironmentVariable($k, [string]$Vars[$k]) }
            # A .NET process, so a message the script writes to stderr is text here, not an error record
            $psi = New-Object Diagnostics.ProcessStartInfo $powershell
            $psi.Arguments = "-NoProfile -ExecutionPolicy Bypass -File `"$script`" $($ScriptArgs -join ' ')"
            $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true; $psi.UseShellExecute = $false
            $p = [Diagnostics.Process]::Start($psi)
            $stdout = $p.StandardOutput.ReadToEndAsync(); $stderr = $p.StandardError.ReadToEndAsync()
            $p.WaitForExit()
            return [pscustomobject]@{ Out = $stdout.Result + $stderr.Result; Code = $p.ExitCode; Calls = ([IO.File]::ReadAllText("$scratch\calls")).Trim() }
        } finally {
            foreach ($n in $envNames) { [Environment]::SetEnvironmentVariable($n, $saved[$n]) }
        }
    }
    function Expect([string]$Name, $R, [int]$Code, [string]$Has, [string]$HasNot = "") {
        if ($R.Code -ne $Code) { Fail "${Name}: exit $($R.Code), wanted $Code. Output: $($R.Out)"; return }
        if (-not $R.Out.Contains($Has)) { Fail "${Name}: output lacks '$Has'. Output: $($R.Out)"; return }
        if ($HasNot -and $R.Out.Contains($HasNot)) { Fail "${Name}: output holds '$HasNot'. Output: $($R.Out)"; return }
        Write-Host "ok: $Name"
    }
    function Ran([string]$Name, $R, [string]$Want) {
        if ($R.Calls -eq $Want) { Write-Host "ok: $Name" } else { Fail "${Name}: recorded '$($R.Calls)', wanted '$Want'" }
    }
    function Set-InstalledPpm([string]$Version) { Set-Content -Encoding ascii $ppmStub "@echo off`r`necho $Version" }
    function Remove-InstalledPpm { Remove-Item $ppmStub -ErrorAction SilentlyContinue }

    # --- the Windows switch: the version decides, with no edit to the script
    $r = Invoke-Case @{ PPM_DRY_RUN = 1 }
    Expect "stable whose 0.28.0 has no win32 package falls back to 0.27.4" $r 0 "Would run: bun add -g @hienlh/ppm@0.27.4" "@0.28.0"
    if ($r.Out.Contains("has no build for win32-x64")) { Write-Host "ok: it says why" } else { Fail "it does not say why. $($r.Out)" }
    $r = Invoke-Case @{ PPM_DRY_RUN = 1; PPM_VERSION = "0.28.1" }
    Expect "a version with a win32 package installs on Windows" $r 0 "Would run: bun add -g @hienlh/ppm@0.28.1" "has no build"
    Ran "a dry run runs nothing" $r ""
    $r = Invoke-Case @{ PPM_DRY_RUN = 1; PPM_CHANNEL = "beta" }
    Expect "beta follows next" $r 0 "@hienlh/ppm@0.28.1-beta.1"
    $r = Invoke-Case @{ PPM_DRY_RUN = 1; PPM_FALLBACK_VERSION = "0.27.2" }
    Expect "the fallback is switchable" $r 0 "@hienlh/ppm@0.27.2"
    $r = Invoke-Case @{ PPM_DRY_RUN = 1; PPM_VERSION = "0.27.4" }
    Expect "a TS version installs as it is" $r 0 "@hienlh/ppm@0.27.4" "has no build"
    $r = Invoke-Case @{ PPM_VERSION = "0.28.1" }
    Expect "a real run installs with bun" $r 0 "Installed, but ppm is not on PATH yet" "has no build"
    Ran "a real run calls bun add -g once" $r "bun add -g @hienlh/ppm@0.28.1 --registry $registry"
    $r = Invoke-Case @{ PPM_VERSION = "0.28.1"; PPM_INSTALLER = "npm" }
    Ran "PPM_INSTALLER=npm uses npm" $r "npm install -g @hienlh/ppm@0.28.1 --registry $registry"
    $r = Invoke-Case @{ PPM_DRY_RUN = 1 } @("-DryRun")
    Expect "-DryRun works" $r 0 "Dry run, nothing installed"
    $r = Invoke-Case @{ PPM_DRY_RUN = 1; PPM_VERSION = "9.9.9" }
    Expect "a version the registry lacks fails" $r 1 "the registry has no @hienlh/ppm@9.9.9"
    $r = Invoke-Case @{ PPM_DRY_RUN = 1; PPM_CHANNEL = "nightly" }
    Expect "an unknown channel is refused" $r 1 "PPM_CHANNEL is stable or beta"
    $r = Invoke-Case @{ PPM_DRY_RUN = 1; PROCESSOR_ARCHITECTURE = "ARM64" }
    Expect "Windows on ARM is refused" $r 1 "no Windows build for ARM64"

    # --- what the machine already has
    $r = Invoke-Case @{ PPM_DRY_RUN = 1; PPM_VERSION = "0.28.1"; FAKE_BUN_VERSION = "1.4.3" }
    Expect "Bun older than 1.4.4 is refused for a Rust build" $r 1 "Bun 1.4.3 is too old"
    $r = Invoke-Case @{ PPM_DRY_RUN = 1; PPM_VERSION = "0.28.1"; FAKE_BUN_VERSION = "1.4.4" }
    Expect "Bun 1.4.4 is enough" $r 0 "@0.28.1"
    $r = Invoke-Case @{ PPM_DRY_RUN = 1; FAKE_BUN_VERSION = "1.2.0" }
    Expect "the Bun floor is for the Rust build only" $r 0 "@0.27.4"
    Rename-Item "$scratch\stubs\bun.cmd" "bun.cmd.off"
    $r = Invoke-Case @{ PPM_DRY_RUN = 1 }
    Expect "no Bun: says how to install it" $r 1 "Bun is not installed"
    Rename-Item "$scratch\stubs\bun.cmd.off" "bun.cmd"

    Set-InstalledPpm "0.28.1"
    $r = Invoke-Case @{ PPM_VERSION = "0.28.1" }
    Expect "the same version is left alone" $r 0 "Already installed: ppm 0.28.1"
    Ran "and nothing runs" $r ""
    Set-InstalledPpm "0.27.4"
    $r = Invoke-Case @{ PPM_DRY_RUN = 1; PPM_VERSION = "0.28.1" }
    Expect "0.27.4 upgrades straight to a Rust build" $r 0 "Upgrading: ppm 0.27.4 -> 0.28.1" "Go to"
    Set-InstalledPpm "0.27.3"
    $r = Invoke-Case @{ PPM_DRY_RUN = 1; PPM_VERSION = "0.28.1" }
    Expect "0.27.3 upgrades straight too" $r 0 "Upgrading: ppm 0.27.3 -> 0.28.1"
    Set-InstalledPpm "0.27.2"
    $r = Invoke-Case @{ PPM_DRY_RUN = 1; PPM_VERSION = "0.28.1" }
    Expect "0.27.2 goes through 0.27.4 first" $r 1 "Go to 0.27.4 first" "Would run"
    Ran "and installs nothing" $r ""
    $r = Invoke-Case @{ PPM_DRY_RUN = 1; PPM_VERSION = "0.27.4" }
    Expect "0.27.2 can install 0.27.4" $r 0 "Upgrading: ppm 0.27.2 -> 0.27.4"
    Set-InstalledPpm "0.28.0-beta.3"
    $r = Invoke-Case @{ PPM_DRY_RUN = 1; PPM_VERSION = "0.28.1" }
    Expect "a Rust beta upgrades to a stable" $r 0 "Upgrading: ppm 0.28.0-beta.3 -> 0.28.1"
    Remove-InstalledPpm

    # --- the registry
    $r = Invoke-Case @{ PPM_DRY_RUN = 1; PPM_NPM_REGISTRY = "http://127.0.0.1:9" }
    Expect "an unreachable registry fails" $r 1 "could not read the registry's dist-tags"
    Ran "without installing" $r ""
} finally {
    Stop-Process -Id $registryProc.Id -Force -ErrorAction SilentlyContinue
    Remove-Item -Recurse -Force $scratch -ErrorAction SilentlyContinue
}
if ($fails -gt 0) { Write-Host "$fails check(s) failed" -ForegroundColor Red; exit 1 }
Write-Host "all checks passed"
