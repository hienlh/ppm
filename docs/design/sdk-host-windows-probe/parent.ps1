param([string]$Bun, [string]$Probe, [string]$Mode, [switch]$Kill)
# Stands in for Rust: starts the probe host with piped stdio (CreateProcess with inheritable pipe ends, as Rust's
# std::process does), reads its first line, then either lets it exit by itself or kills it (TerminateProcess, the
# kill -9 case), and times EOF on the host's stdout/stderr. A marker file written ~6 s later by the host's child
# says whether that child outlived the host.
$marker = "C:\Users\ppm\sdkprobe\marker-$Mode.txt"
Remove-Item $marker -ErrorAction SilentlyContinue
$psi = New-Object System.Diagnostics.ProcessStartInfo
$psi.FileName = $Bun
$stay = ""
if ($Kill) { $stay = " stay" }
$psi.Arguments = "`"$Probe`" $Mode$stay"
$psi.UseShellExecute = $false
$psi.RedirectStandardInput = $true
$psi.RedirectStandardOutput = $true
$psi.RedirectStandardError = $true
$p = [System.Diagnostics.Process]::Start($psi)
$errTask = $p.StandardError.ReadToEndAsync()
$sw = [Diagnostics.Stopwatch]::StartNew()
$first = $p.StandardOutput.ReadLine()
if ($Kill) { $sw.Restart(); $p.Kill() }
$p.WaitForExit()
$exitMs = $sw.ElapsedMilliseconds
$rest = $p.StandardOutput.ReadToEnd()
$eofMs = $sw.ElapsedMilliseconds
$null = $errTask.Wait(60000)
$errMs = $sw.ElapsedMilliseconds
$info = $first | ConvertFrom-Json
Start-Sleep -Seconds 9
$how = "exit"
if ($Kill) { $how = "killed" }
"bun=$($info.bun) spawn=$Mode host=$how hostGoneMs=$exitMs stdoutEofMs=$eofMs stderrEofMs=$errMs childOutlivedHost=$(Test-Path $marker)"
