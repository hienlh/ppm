# Takes the relay stand-in's only pipe instance and holds it, so the next connection finds the pipe busy.
$c = New-Object System.IO.Pipes.NamedPipeClientStream('.', 'ProtectedPrefix\Administrators\ppm-console-host-relay', [System.IO.Pipes.PipeDirection]::InOut)
$c.Connect(5000)
Start-Sleep -Seconds 20
$c.Dispose()
