param(
    [int]$Frames = 60,
    [switch]$NativeCapture
)

Write-Host "Building release binary..."
cargo build --release --bin openskydive
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$exe = Join-Path $PSScriptRoot "..\target\release\openskydive.exe"
$args = @("bench", "--frames", "$Frames", "--with-inference", "--backend", "mock-fast")
if ($NativeCapture) { $args += "--native-capture" }

& $exe @args
