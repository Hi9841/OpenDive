$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root

try {
    Write-Host "Running OpenDive Real-World User Workflow Suite (Chrome SaaS Form, Calc->Notepad, Vault ZDR, Live HUD)..."
    cargo test -p opendive-cli --test user_workflows -- --ignored --nocapture
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}
finally {
    Pop-Location
}
