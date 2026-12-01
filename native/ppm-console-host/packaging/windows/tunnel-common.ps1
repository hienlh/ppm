# Shared by tunnel-install.ps1, set-tunnel.ps1 and tunnel-uninstall.ps1 (security design D19.2):
# the tunnel door's fixed names, the pinned cloudflared, and the firewall rules that confine it.
# Dot-sourced after console-host-common.ps1; changes nothing by itself.

$TunnelServiceName = 'PPMConsoleHostTunnel'
# cloudflared 2026.3.0, windows-amd64. The hash is Cloudflare's own: the release notes and the
# GitHub asset digest of that release both give it, and the file downloaded on 01/12 matched.
$CloudflaredVersion = '2026.3.0'
$CloudflaredSha256 = '59b12880b24af581cf5b1013db601c7d843b9b097e9c78aa5957c7f39f741885'
$CloudflaredDir = Join-Path $ProgramDir 'cloudflared'
$CloudflaredExe = Join-Path $CloudflaredDir 'cloudflared.exe'
# Written by the core on set-tunnel (tunnel.json, config.yml, credentials.json); read-only for the tunnel service.
$TunnelDataDir = Join-Path $DataDir 'tunnel'
# cloudflared's own log: the one place the tunnel service may write.
$TunnelLogDir = Join-Path $DataDir 'tunnel-log'
$TunnelRecord = Join-Path $DataDir 'tunnel-record.json'
$AdminPipeName = 'ProtectedPrefix\Administrators\ppm-console-host-admin'

# The fixed command line (D19.2, T8): no self-update, no remote diagnostics, metrics on loopback only.
$TunnelImagePath = ('"{0}" tunnel --no-autoupdate --management-diagnostics=false --metrics 127.0.0.1:0 --loglevel info --logfile "{1}" --config "{2}" run' -f $CloudflaredExe, (Join-Path $TunnelLogDir 'cloudflared.log'), (Join-Path $TunnelDataDir 'config.yml'))

# NT SERVICE\PPMConsoleHostTunnel: S-1-5-80 and the SHA-1 of the upper-cased name in UTF-16LE, as
# five little-endian numbers. Computed so folders can name it before the service exists; the core
# computes the same (tunnel_config::service_sid, checked against TrustedInstaller's SID).
function Get-ServiceSid([string]$Name) {
  $sha = [Security.Cryptography.SHA1]::Create()
  $h = $sha.ComputeHash([Text.Encoding]::Unicode.GetBytes($Name.ToUpperInvariant()))
  $parts = 0..4 | ForEach-Object { [BitConverter]::ToUInt32($h, $_ * 4) }
  'S-1-5-80-' + ($parts -join '-')
}
$TunnelServiceSid = Get-ServiceSid $TunnelServiceName

# Outbound only, all block rules tied to the tunnel service's SID (Windows Firewall lets a block win
# over any allow, so the allowed traffic is what these leave out): Cloudflare's edge on TCP/UDP 7844,
# TCP 443 for its API, UDP 53, and the core's door on 127.0.0.1:8445. Everything else is blocked:
# the LAN, Tailscale's CGNAT range, other loopback ports, any other port.
$PublicV4 = @('0.0.0.0-126.255.255.255', '128.0.0.0-255.255.255.255')
$PublicV6 = @('::', '::2-ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff')
$PrivateRanges = @('10.0.0.0/8', '172.16.0.0/12', '192.168.0.0/16', '169.254.0.0/16', '100.64.0.0/10', '224.0.0.0/4', 'fc00::/7', 'fe80::/10', 'ff00::/8')
$TunnelRules = @(
  @{ Name = 'PPM-ConsoleHost-Tunnel-Block-Tcp'; Protocol = 'TCP'; RemotePort = @('1-442', '444-7843', '7845-65535'); RemoteAddress = $PublicV4 + $PublicV6 },
  @{ Name = 'PPM-ConsoleHost-Tunnel-Block-Udp'; Protocol = 'UDP'; RemotePort = @('1-52', '54-7843', '7845-65535'); RemoteAddress = @('Any') },
  @{ Name = 'PPM-ConsoleHost-Tunnel-Block-Private'; Protocol = 'Any'; RemotePort = $null; RemoteAddress = $PrivateRanges },
  @{ Name = 'PPM-ConsoleHost-Tunnel-Block-Loopback'; Protocol = 'TCP'; RemotePort = @('1-8444', '8446-65535'); RemoteAddress = @('127.0.0.0/8', '::1') }
)

function Get-TunnelRulesPresent {
  @($TunnelRules | Where-Object { Get-NetFirewallRule -Name $_.Name -ErrorAction SilentlyContinue } | ForEach-Object { $_.Name })
}

function New-TunnelRules {
  foreach ($r in $TunnelRules) {
    $ruleArgs = @{ Name = $r.Name; DisplayName = $r.Name; Direction = 'Outbound'; Action = 'Block'; Service = $TunnelServiceName; Protocol = $r.Protocol; RemoteAddress = $r.RemoteAddress; Profile = 'Any' }
    if ($r.RemotePort) { $ruleArgs.RemotePort = $r.RemotePort }
    New-NetFirewallRule @ruleArgs -ErrorAction Stop | Out-Null
  }
}

function Remove-TunnelRules {
  foreach ($r in $TunnelRules) { Remove-NetFirewallRule -Name $r.Name -ErrorAction SilentlyContinue }
}

# Things on this machine that control a Cloudflare account and so could start a second connector for
# the tunnel (D19.4, T1): cert.pem and the cert.pem.bak-* copies PPM leaves in every profile's
# .cloudflared folder, and TUNNEL_ORIGIN_CERT for the machine or any loaded user. Only a detection:
# a dashboard signed in in a browser, or a token kept elsewhere, cannot be seen from here.
function Find-OriginCerts {
  $found = @()
  $profiles = @(Get-CimInstance Win32_UserProfile -ErrorAction SilentlyContinue | Where-Object { $_.LocalPath } | ForEach-Object { $_.LocalPath })
  foreach ($p in $profiles) {
    $dir = Join-Path $p '.cloudflared'
    if (Test-Path -LiteralPath $dir) {
      $found += @(Get-ChildItem -LiteralPath $dir -Force -File -ErrorAction SilentlyContinue | Where-Object { $_.Name -like 'cert.pem*' } | ForEach-Object { $_.FullName })
    }
  }
  if ([Environment]::GetEnvironmentVariable('TUNNEL_ORIGIN_CERT', 'Machine')) { $found += 'TUNNEL_ORIGIN_CERT (machine environment)' }
  foreach ($k in @(Get-ChildItem -Path 'Registry::HKEY_USERS' -ErrorAction SilentlyContinue)) {
    $v = (Get-ItemProperty -Path (Join-Path $k.PSPath 'Environment') -Name 'TUNNEL_ORIGIN_CERT' -ErrorAction SilentlyContinue).TUNNEL_ORIGIN_CERT
    if ($v) { $found += "TUNNEL_ORIGIN_CERT (user $($k.PSChildName))" }
  }
  $found
}

# One request line to the core's admin pipe, one reply line back (elevated administrators only).
function Send-AdminRequest([string]$Json) {
  $pipe = New-Object IO.Pipes.NamedPipeClientStream('.', $AdminPipeName, [IO.Pipes.PipeDirection]::InOut)
  try {
    $pipe.Connect(5000)
    $w = New-Object IO.StreamWriter($pipe, (New-Object Text.UTF8Encoding($false)))
    $w.AutoFlush = $true
    $w.Write($Json + "`n")
    $r = New-Object IO.StreamReader($pipe, [Text.Encoding]::UTF8)
    $line = $r.ReadLine()
    if (-not $line) { throw 'the admin pipe gave no answer' }
    $line | ConvertFrom-Json
  } finally {
    $pipe.Dispose()
  }
}

# Ends any process still running the pinned cloudflared of this install, by exact path and process id.
function Stop-TunnelProcesses {
  foreach ($p in @(Get-CimInstance Win32_Process -Filter "Name = 'cloudflared.exe'" -ErrorAction SilentlyContinue | Where-Object { $_.ExecutablePath -ieq $CloudflaredExe })) {
    Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue
  }
}
