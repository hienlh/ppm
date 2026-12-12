# A stand-in for the Console Host service's relay pipe (ppm/89 G3 VM test): one instance at a time on the real,
# protected name (an elevated shell may create it). Mode echo sends every record back; close ends the pipe after the
# first record. What it sees goes to relay-standin.log.
param([string]$Mode = 'echo', [string]$Log = 'C:\Users\ppm\p89g2\relay-standin.log')
$name = 'ProtectedPrefix\Administrators\ppm-console-host-relay'
function ReadExact($s, [int]$n) {
  $buf = New-Object byte[] $n
  $off = 0
  while ($off -lt $n) {
    $r = $s.Read($buf, $off, $n - $off)
    if ($r -le 0) { return $null }
    $off += $r
  }
  return , $buf
}
while ($true) {
  $server = New-Object System.IO.Pipes.NamedPipeServerStream($name, [System.IO.Pipes.PipeDirection]::InOut, 1, [System.IO.Pipes.PipeTransmissionMode]::Byte)
  $server.WaitForConnection()
  Add-Content -Path $Log -Value 'connected'
  try {
    while ($true) {
      $head = ReadExact $server 4
      if ($null -eq $head) { break }
      $len = ([int]$head[0] -shl 24) -bor ([int]$head[1] -shl 16) -bor ([int]$head[2] -shl 8) -bor [int]$head[3]
      $body = ReadExact $server $len
      if ($null -eq $body) { break }
      Add-Content -Path $Log -Value "record $len"
      if ($Mode -eq 'close') { break }
      $server.Write($head, 0, 4); $server.Write($body, 0, $len); $server.Flush()
    }
  } catch { Add-Content -Path $Log -Value "error $($_.Exception.Message)" }
  $server.Dispose()
  Add-Content -Path $Log -Value 'ended'
}
