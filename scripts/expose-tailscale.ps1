param([int]$HttpsPort = 8443)
$ErrorActionPreference = 'Stop'
$tailscaleExe = Join-Path $env:ProgramFiles 'Tailscale\tailscale.exe'
if (!(Test-Path -LiteralPath $tailscaleExe)) { throw 'Install and connect Tailscale first.' }
# A separate HTTPS listener preserves TMS's existing port 443 and path mappings.
# Explicit IPv4 loopback avoids localhost resolving to an unbound IPv6 address.
& $tailscaleExe serve --bg --yes "--https=$HttpsPort" http://127.0.0.1:1422
if ($LASTEXITCODE -ne 0) { throw 'Tailscale Serve configuration failed.' }
$status = & $tailscaleExe status --json | ConvertFrom-Json
$dnsName = ([string]$status.Self.DNSName).TrimEnd('.')
Write-Output "TikTok Archiver: https://${dnsName}:$HttpsPort"
Write-Output 'Local access: http://localhost:1422 (desktop app must be running).'
