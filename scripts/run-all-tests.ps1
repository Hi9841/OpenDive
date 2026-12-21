$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root

try {
    Write-Host "=== [1/2] Rust workspace and desktop capture tests ==="
    cargo test --workspace
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    Write-Host "`n=== [2/2] Release Build Verification ==="
    forge build --release --workspace
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    Write-Host "`nWorkspace checks passed. Interactive workflows require a separate run." -ForegroundColor Green
}
finally {
    Pop-Location
}
