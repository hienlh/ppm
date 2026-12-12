# ppm/89 G3 on the Windows VM: /ws/console-host-relay of ppm-rs against a stand-in on the real relay pipe. Scratch home.
$ErrorActionPreference = 'Continue'
$dir = 'C:\Users\ppm\p89g2'
$exe = "$dir\ppm-server.exe"
$port = 8961
$env:PPM_RS_HOME = "$dir\home"
Remove-Item -Recurse -Force "$dir\home", "$dir\relay-standin.log", "$dir\token.txt" -ErrorAction SilentlyContinue
$srv = Start-Process -FilePath $exe -ArgumentList '__serve__', $port, '127.0.0.1' -WindowStyle Hidden -PassThru -RedirectStandardError "$dir\server.err.log" -RedirectStandardOutput "$dir\server.out.log"
"server pid=$($srv.Id)"
for ($i = 0; $i -lt 60; $i++) { try { if ((Invoke-WebRequest -UseBasicParsing "http://127.0.0.1:$port/api/health").StatusCode -eq 200) { break } } catch {}; Start-Sleep -Milliseconds 500 }
& bun "$dir\read-token.ts" | Out-Host
function Client($mode) { "$mode -> " + ((& bun "$dir\relay-client.ts" $port $mode 2>&1) -join ' ') }
function StandIn($mode) { Start-Process powershell -ArgumentList '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "$dir\relay-standin.ps1", '-Mode', $mode -WindowStyle Hidden -PassThru }

Client 'open'   # A: no service

$st = StandIn 'echo'; Start-Sleep -Seconds 2
Client 'echo'   # B: bytes both ways through the real pipe
Client 'replace'   # C: a newer viewer takes over; its connect waits out the busy pipe until the first lets go
$holder = Start-Process powershell -ArgumentList '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "$dir\relay-holder.ps1" -WindowStyle Hidden -PassThru
Start-Sleep -Seconds 2
Client 'open'   # D: the only instance is held: busy after the connect timeout
Stop-Process -Id $holder.Id -Force -ErrorAction SilentlyContinue
Stop-Process -Id $st.Id -Force

$st = StandIn 'close'; Start-Sleep -Seconds 2
Client 'frame'   # E: the service ends the pipe
Stop-Process -Id $st.Id -Force

Get-Content "$dir\relay-standin.log" | Out-Host
Stop-Process -Id $srv.Id -Force
Get-Content "$dir\server.err.log" | Select-String 'console-host-relay|Refused' | Select-Object -Last 20 | Out-Host
