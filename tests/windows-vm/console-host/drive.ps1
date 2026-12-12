# ppm/89 G2 on the Windows VM: the real named-pipe client of ppm-rs against a stand-in service, the clipboard read,
# the restart (aborted at once), a sent file into Downloads. Scratch home only.
$ErrorActionPreference = 'Continue'
$dir = 'C:\Users\ppm\p89g2'
$exe = "$dir\ppm-server.exe"
$port = 8961
$env:PPM_RS_HOME = "$dir\home"
Remove-Item -Recurse -Force "$dir\home" -ErrorAction SilentlyContinue
$srv = Start-Process -FilePath $exe -ArgumentList '__serve__', $port, '127.0.0.1' -WindowStyle Hidden -PassThru -RedirectStandardError "$dir\server.err.log" -RedirectStandardOutput "$dir\server.out.log"
"server pid=$($srv.Id)"
$base = "http://127.0.0.1:$port"
for ($i = 0; $i -lt 60; $i++) { try { if ((Invoke-WebRequest -UseBasicParsing "$base/api/health").StatusCode -eq 200) { break } } catch {}; Start-Sleep -Milliseconds 500 }
& bun "$dir\read-token.ts" | Out-Host
$token = Get-Content "$dir\token.txt" -Raw
$h = @{ Authorization = "Bearer $token" }
$ho = @{ Authorization = "Bearer $token"; Origin = $base }
function Show($label, [scriptblock]$call) {
  try { $r = & $call; if ($r.RawContentStream) { $body = [Text.Encoding]::UTF8.GetString($r.RawContentStream.ToArray()) } else { $body = $r.Content }; $script:last = $body; "$label -> $($r.StatusCode) $body" }
  catch { $resp = $_.Exception.Response; if ($resp) { "$label -> $([int]$resp.StatusCode) $($_.ErrorDetails.Message)" } else { "$label -> ERROR $($_.Exception.Message)" } }
}
Show 'A status, no service' { Invoke-WebRequest -UseBasicParsing "$base/api/console-host/status" -Headers $h }
Show 'A off, no service' { Invoke-WebRequest -UseBasicParsing -Method Post "$base/api/console-host/off" -Headers $ho -Body '{}' -ContentType 'application/json' }

$st = Start-Process powershell -ArgumentList '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "$dir\standin.ps1", '-Mode', 'on' -WindowStyle Hidden -PassThru
Start-Sleep -Seconds 2
Show 'B status, service on' { Invoke-WebRequest -UseBasicParsing "$base/api/console-host/status" -Headers $h }
Show 'B off' { Invoke-WebRequest -UseBasicParsing -Method Post "$base/api/console-host/off" -Headers $ho -Body '{}' -ContentType 'application/json' }
Show 'B CLI status --json' { [pscustomobject]@{ StatusCode = 'cli'; Content = ((& $exe console-host status --json 2>&1) -join ' ') } }
Stop-Process -Id $st.Id -Force

$st = Start-Process powershell -ArgumentList '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "$dir\standin.ps1", '-Mode', 'silent' -WindowStyle Hidden -PassThru
Start-Sleep -Seconds 2
$t0 = Get-Date
Show 'C status, silent service' { Invoke-WebRequest -UseBasicParsing "$base/api/console-host/status" -Headers $h }
"C took $([int]((Get-Date) - $t0).TotalMilliseconds) ms"
Stop-Process -Id $st.Id -Force
Get-Content "$dir\standin.log" | Out-Host

New-Item -ItemType Directory -Force "$dir\clip" | Out-Null
Set-Content -Path "$dir\clip\báo cáo.txt" -Value 'x' -Encoding UTF8
Set-Clipboard -Path "$dir\clip\báo cáo.txt", "$dir\clip"
Show 'D copied files' { Invoke-WebRequest -UseBasicParsing "$base/api/console-host/copied-files" -Headers $h }
($script:last | ConvertFrom-Json).data.files | ForEach-Object { "D name: $([int[]][char[]]$_.name -join ',') isDir=$($_.isDir) size=$($_.size)" }
"D expected first name: $([int[]][char[]]'báo cáo.txt' -join ',')"

$name = [uri]::EscapeDataString('gửi từ viewer.txt')
Show 'E sent file' { Invoke-WebRequest -UseBasicParsing -Method Put "$base/api/console-host/files?name=$name" -Headers $ho -Body 'hello from G2' }
Get-ChildItem "$env:USERPROFILE\Downloads" | Where-Object { $_.Name -like 'g*viewer*' } | ForEach-Object { "E in Downloads: $([int[]][char[]]$_.Name -join ',') size=$($_.Length)" }

Show 'F restart refused without confirm' { Invoke-WebRequest -UseBasicParsing -Method Post "$base/api/console-host/restart-machine" -Headers $ho -Body '{}' -ContentType 'application/json' }
Show 'F restart' { Invoke-WebRequest -UseBasicParsing -Method Post "$base/api/console-host/restart-machine" -Headers $ho -Body '{"confirm":true}' -ContentType 'application/json' }
& shutdown.exe /a
"F abort exit=$LASTEXITCODE"

Stop-Process -Id $srv.Id -Force
Get-Content "$dir\server.err.log" -Tail 15 | Out-Host
