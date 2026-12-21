$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root

try {
    Write-Host "Running OpenSkydive Real-World User Workflow Suite (Chrome SaaS Form, Calc->Notepad, Vault ZDR, Live HUD)..."
    cargo test -p openskydive-cli --test user_workflows -- --ignored --nocapture
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}
finally {
    Pop-Location
}
