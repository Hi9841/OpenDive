param(
    [ValidateSet("mock_fast", "upstream_proxy")]
    [string]$Engine = "mock_fast",
    [string]$HostAddr = "127.0.0.1",
    [int]$Port = 8787,
    [string]$Upstream = "http://127.0.0.1:8080"
)

$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    Write-Host "Building & starting pure-Rust openskydive-server on ${HostAddr}:${Port} (engine=$Engine, disk_writes=0)"
    $args = @("run", "--release", "--bin", "openskydive-server", "--", "--host", $HostAddr, "--port", "$Port", "--engine", $Engine)
    if ($Engine -eq "upstream_proxy") {
        $args += @("--upstream", $Upstream)
    }
    cargo @args
}
finally {
    Pop-Location
}
