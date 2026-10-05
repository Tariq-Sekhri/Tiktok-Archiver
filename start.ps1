param([switch]$Build)
$ErrorActionPreference = 'Stop'
Push-Location $PSScriptRoot
try {
    if (!(Test-Path -LiteralPath 'node_modules')) {
        npm ci
        if ($LASTEXITCODE -ne 0) { throw 'Dependency installation failed' }
    }
    if ($Build) { npm run desktop:build } else { npm start }
    if ($LASTEXITCODE -ne 0) { throw 'Tauri command failed' }
} finally { Pop-Location }
