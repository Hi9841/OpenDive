param(
    [int]$Frames = 60,
    [switch]$NativeCapture
)

Write-Host "Building release binary..."
cargo build --release --bin opendive
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$exe = Join-Path $PSScriptRoot "..\target\release\opendive.exe"
$args = @("bench", "--frames", "$Frames", "--with-inference", "--backend", "mock-fast")
if ($NativeCapture) { $args += "--native-capture" }

& $exe @args
