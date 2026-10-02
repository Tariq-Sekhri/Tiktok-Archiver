# Run explicitly once to configure this repository's GitHub signing secret.
param([string]$KeyPath = (Join-Path $env:USERPROFILE '.tauri\tiktok-archiver.key'))
$ErrorActionPreference = 'Stop'
if (!(Test-Path -LiteralPath $KeyPath)) { throw "Signing key not found: $KeyPath" }
$repositoryRoot = Split-Path -Parent $PSScriptRoot
$configuration = Get-Content (Join-Path $repositoryRoot 'src-tauri\tauri.conf.json') -Raw | ConvertFrom-Json
$publicKey = (Get-Content -LiteralPath "$KeyPath.pub" -Raw).Trim()
if ($publicKey -ne $configuration.plugins.updater.pubkey) { throw 'This signing key does not match the desktop public key.' }
# Feed through stdin so the key never appears in command arguments or console output.
Get-Content -LiteralPath $KeyPath -Raw | gh secret set TAURI_SIGNING_PRIVATE_KEY --repo Tariq-Sekhri/Tiktok-Archiver
if ($LASTEXITCODE -ne 0) { throw 'GitHub signing secret setup failed.' }
Write-Output 'Updater signing key saved to GitHub. No release was published.'
