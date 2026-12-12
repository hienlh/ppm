<#
Builds the win32-x64 binaries (ppm.exe, ppm-walk.exe; target x86_64-pc-windows-gnu, the one HIEN-PC runs) natively
on the Windows PC, so the Mac keeps its two cargo slots for the darwin and linux builds (docs/release-ci.md,
"Two machines").

  scripts\release-windows.ps1 -Setup                                  once: rustc 1.100.1, zig 0.17.1, cargo-zigbuild
  scripts\release-windows.ps1 rust-hotfix/x                           a hotfix or test build, [profile.release-fast]
  scripts\release-windows.ps1 v0.28.0-beta.3 -CargoProfile release    a release build (fat LTO)

Memory is the limit on this PC, not CPU: ppm-server is one crate, and its rustc alone reached 14 GB of private memory
with no LTO (2026-12-12, Windows rustc has no jemalloc). So the build starts only with -MinFreeCommitGB free (default
24: that peak plus the PC's 10 GB floor), and runs inside a Windows job object capped at -MemoryCapGB: past the cap
rustc fails with an allocation error instead of taking memory from PPM and the chats.

The source is a worktree of the ref, never the working tree. Tools and the target directory live under -ToolsDir
(default $env:PPM_BUILD_TOOLS, else D:\ppm-build), off the nearly full C:. The target directory is kept between runs,
so dependencies compile once. Output: dist\release-windows\<ref>[-<profile>]\ppm-rs-win32-x64.tar.gz with a .sha256,
and cargo's timing report. Uploads and publishes nothing.
#>
param(
    [Parameter(Position = 0)][string]$Ref,
    [ValidateSet('release', 'release-fast')][string]$CargoProfile = 'release-fast',
    [int]$Jobs = 8,
    [double]$MinFreeCommitGB = 24,
    [double]$MemoryCapGB = 18,
    [string]$ToolsDir = $(if ($env:PPM_BUILD_TOOLS) { $env:PPM_BUILD_TOOLS } else { 'D:\ppm-build' }),
    [switch]$Setup
)
$ErrorActionPreference = 'Stop'
function Die($msg) { throw "release-windows: $msg" }
$toolchain = '1.100.1'
$zigVersion = '0.17.1'
$zigSha = 'b03f477a1943673e02aca0f570e8030dffd536ce1f45cbc4d3326ec31159562e'
$zigbuildVersion = '0.24.1'
$repo = (Resolve-Path "$PSScriptRoot\..").Path
$zigDir = "$ToolsDir\tools\zig-x86_64-windows-$zigVersion"
$zigbuildDir = "$ToolsDir\tools\cargo-zigbuild-$zigbuildVersion"
$env:RUSTUP_HOME = "$ToolsDir\rustup"
$env:CARGO_HOME = "$ToolsDir\cargo-home"
$rustup = Join-Path $env:USERPROFILE '.cargo\bin\rustup.exe'

function Get-Checked($url, $sha, $path) {
    if (-not (Test-Path $path)) { Invoke-WebRequest $url -OutFile $path -UseBasicParsing }
    $got = (Get-FileHash $path -Algorithm SHA256).Hash.ToLower()
    if ($got -ne $sha.ToLower()) { Remove-Item $path; Die "$path has sha256 $got, expected $sha" }
}

if ($Setup) {
    New-Item -ItemType Directory -Force "$ToolsDir\downloads", "$ToolsDir\tools", $env:RUSTUP_HOME, $env:CARGO_HOME | Out-Null
    if (-not (Test-Path $rustup)) { Die "rustup is not installed (https://rustup.rs)" }
    & $rustup toolchain install $toolchain --profile minimal --target x86_64-pc-windows-gnu
    if ($LASTEXITCODE -ne 0) { Die 'rustup toolchain install failed' }
    $zip = "$ToolsDir\downloads\zig-$zigVersion.zip"
    Get-Checked "https://ziglang.org/download/$zigVersion/zig-x86_64-windows-$zigVersion.zip" $zigSha $zip
    if (-not (Test-Path $zigDir)) { Expand-Archive $zip -DestinationPath "$ToolsDir\tools" }
    $base = "https://github.com/rust-cross/cargo-zigbuild/releases/download/v$zigbuildVersion"
    $sha = ([Text.Encoding]::ASCII.GetString((Invoke-WebRequest "$base/cargo-zigbuild-x86_64-pc-windows-msvc.zip.sha256" -UseBasicParsing).Content) -split '\s+')[0]
    $zip = "$ToolsDir\downloads\cargo-zigbuild-$zigbuildVersion.zip"
    Get-Checked "$base/cargo-zigbuild-x86_64-pc-windows-msvc.zip" $sha $zip
    Expand-Archive $zip -DestinationPath $zigbuildDir -Force
    Write-Host "Tools ready under $ToolsDir."
    if (-not $Ref) { return }
}
if (-not $Ref) { Die 'usage: scripts\release-windows.ps1 <ref> [-CargoProfile release|release-fast] | -Setup' }
foreach ($p in "$zigDir\zig.exe", "$zigbuildDir\cargo-zigbuild.exe") { if (-not (Test-Path $p)) { Die "$p is missing: run with -Setup" } }

$free = [math]::Round((Get-CimInstance Win32_OperatingSystem).FreeVirtualMemory / 1MB, 1)
if ($free -lt $MinFreeCommitGB) { Die "free commit is $free GB, below $MinFreeCommitGB GB: wait for memory (memory_wait)" }

$commit = git -C $repo rev-parse --verify --quiet "$Ref^{commit}"
if (-not $commit) { Die "no ref $Ref here (git fetch --tags)" }
$cargoToml = (git -C $repo show "${commit}:ppm-server/Cargo.toml") -join "`n"
$version = [regex]::Match($cargoToml, '(?m)^\[package\][^\[]*?^version\s*=\s*"([^"]+)"').Groups[1].Value
if (-not $version) { Die 'no version in ppm-server/Cargo.toml' }
if ($Ref -like 'v*' -and $Ref -ne "v$version") { Die "$Ref does not name ppm-server/Cargo.toml's version $version" }
$stamp = if ($CargoProfile -eq 'release') { '' } else { "-$CargoProfile" }
$out = Join-Path $repo ('dist\release-windows\' + ($Ref -replace '[\\/:]', '_') + $stamp)
if (Test-Path $out) { Remove-Item -Recurse -Force $out }
New-Item -ItemType Directory -Force $out | Out-Null

# A job object whose memory cap every process of the build inherits (cargo, rustc, zig).
Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices;
public static class PpmBuildJob {
    [StructLayout(LayoutKind.Sequential)] struct Basic { public long a, b; public uint LimitFlags; public UIntPtr c, d; public uint e; public UIntPtr f; public uint g, h; }
    [StructLayout(LayoutKind.Sequential)] struct Io { public ulong a, b, c, d, e, f; }
    [StructLayout(LayoutKind.Sequential)] struct Ext { public Basic B; public Io I; public UIntPtr ProcessMemoryLimit, JobMemoryLimit, PeakProcess, PeakJob; }
    [DllImport("kernel32", SetLastError = true)] static extern IntPtr CreateJobObject(IntPtr a, string n);
    [DllImport("kernel32", SetLastError = true)] static extern bool SetInformationJobObject(IntPtr j, int c, ref Ext i, int l);
    [DllImport("kernel32", SetLastError = true)] static extern bool AssignProcessToJobObject(IntPtr j, IntPtr p);
    [DllImport("kernel32", SetLastError = true)] static extern bool QueryInformationJobObject(IntPtr j, int c, ref Ext i, int l, IntPtr r);
    public static IntPtr Cap(IntPtr process, ulong bytes) {
        IntPtr job = CreateJobObject(IntPtr.Zero, null);
        Ext e = new Ext(); e.B.LimitFlags = 0x200 | 0x2000; // JOB_MEMORY | KILL_ON_JOB_CLOSE
        e.JobMemoryLimit = new UIntPtr(bytes);
        if (!SetInformationJobObject(job, 9, ref e, Marshal.SizeOf(e))) throw new System.ComponentModel.Win32Exception();
        if (!AssignProcessToJobObject(job, process)) throw new System.ComponentModel.Win32Exception();
        return job;
    }
    public static double PeakGB(IntPtr job) {
        Ext e = new Ext(); QueryInformationJobObject(job, 9, ref e, Marshal.SizeOf(e), IntPtr.Zero);
        return e.PeakJob.ToUInt64() / 1073741824.0;
    }
}
'@

$src = "$ToolsDir\src-$PID"
git -C $repo worktree add --detach --quiet $src $commit
if ($LASTEXITCODE -ne 0) { Die 'git worktree add failed' }
try {
    $env:PATH = "$zigDir;$zigbuildDir;$(Split-Path $rustup);$env:PATH"
    $env:CARGO_TARGET_DIR = "$ToolsDir\target-win32-x64"
    $env:CARGO_INCREMENTAL = '0'
    Write-Host "== win32-x64 $Ref ($($commit.Substring(0, 9)), $version), $CargoProfile, -j $Jobs, cap $MemoryCapGB GB, free commit $free GB"
    $started = Get-Date
    $psi = New-Object Diagnostics.ProcessStartInfo 'cargo'
    $psi.Arguments = "+$toolchain zigbuild --locked --profile $CargoProfile -j $Jobs -p ppm-server -p ppm-walk --target x86_64-pc-windows-gnu --timings"
    $psi.WorkingDirectory = $src
    $psi.UseShellExecute = $false
    $p = [Diagnostics.Process]::Start($psi)
    $job = [PpmBuildJob]::Cap($p.Handle, [uint64]($MemoryCapGB * 1GB))
    $p.PriorityClass = 'BelowNormal'
    $p.WaitForExit()
    $peak = [math]::Round([PpmBuildJob]::PeakGB($job), 1)
    $secs = [int]((Get-Date) - $started).TotalSeconds
    if ($p.ExitCode -ne 0) { Die "cargo failed (exit $($p.ExitCode)) after ${secs}s; peak $peak GB of the $MemoryCapGB GB cap" }
    Write-Host "   built in ${secs}s, peak memory $peak GB"

    $built = "$env:CARGO_TARGET_DIR\x86_64-pc-windows-gnu\$CargoProfile"
    $stage = "$out\x-win32-x64"
    New-Item -ItemType Directory -Force $stage | Out-Null
    Copy-Item "$built\ppm-server.exe" "$stage\ppm.exe"
    Copy-Item "$built\ppm-walk.exe" "$stage\ppm-walk.exe"
    if ([Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes("$stage\ppm.exe")).Contains('PPM_RS_TEST_NPM_PACKAGE')) { Die 'a contract-tests build' }
    $got = & "$stage\ppm.exe" --version
    if ($got -ne $version) { Die "ppm.exe --version says $got, not $version" }
    Write-Host "   ppm.exe --version: $got"
    $name = 'ppm-rs-win32-x64.tar.gz'
    tar -czf "$out\$name" -C $stage ppm.exe ppm-walk.exe
    $sha = (Get-FileHash "$out\$name" -Algorithm SHA256).Hash.ToLower()
    [IO.File]::WriteAllText("$out\$name.sha256", "$sha  $name`n")
    Get-ChildItem "$env:CARGO_TARGET_DIR\cargo-timings\*.html" | Sort-Object LastWriteTime | Select-Object -Last 1 | Copy-Item -Destination "$out\cargo-timing-win32-x64.html"
    Write-Host "Built $version for win32-x64 in $out (sha256 $sha). Nothing was uploaded."
} finally {
    git -C $repo worktree remove --force $src
}
