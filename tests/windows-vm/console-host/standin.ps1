# A stand-in for the Console Host service's control pipe (ppm/89 G2 VM test): listens on the real, protected pipe name
# (an elevated shell may create it) and answers one JSON line per connection from $Mode.
param([string]$Mode = 'on', [string]$Log = 'C:\Users\ppm\p89g2\standin.log')
$name = 'ProtectedPrefix\Administrators\ppm-console-host-control'
$hello = '{"ok":true,"coreVersion":"1.0.0","uiVersion":"1.0.2","protocolVersion":1,"minProtocol":1,"relay":true}'
$status = '{"ok":true,"mode":"real","expiresAt":null,"direct":{"listening":true,"url":"https://win-vm.tail1.ts.net:8444"},"relay":{"enabled":true},"session":null,"tunnel":null,"lockout":{"direct":false,"relay":false,"tunnel":false},"passkeys":{"direct":1,"relay":0,"tunnel":0}}'
# The next instance is opened before a connection is answered, as a real service keeps one listening: no moment
# without a pipe for a client's second connection to miss.
$next = New-Object System.IO.Pipes.NamedPipeServerStream($name, [System.IO.Pipes.PipeDirection]::InOut, 4)
while ($true) {
  $server = $next
  $server.WaitForConnection()
  $next = New-Object System.IO.Pipes.NamedPipeServerStream($name, [System.IO.Pipes.PipeDirection]::InOut, 4)
  $reader = New-Object System.IO.StreamReader($server)
  $writer = New-Object System.IO.StreamWriter($server)
  $line = $reader.ReadLine()
  Add-Content -Path $Log -Value ("asked " + $line)
  $cmd = ($line | ConvertFrom-Json).cmd
  if ($Mode -eq 'silent') { Start-Sleep -Seconds 10 }
  else {
    $answer = switch ($cmd) { 'hello' { $hello } 'status' { $status } 'off' { '{"ok":true}' } default { '{"error":"unknown"}' } }
    $writer.Write($answer + "`n"); $writer.Flush()
  }
  $server.Dispose()
}
