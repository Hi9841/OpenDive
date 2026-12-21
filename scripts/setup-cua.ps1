# Download the upstream Windows x64 runtime into this checkout only.
$ErrorActionPreference = "Stop"
$version = "0.82.1"
$root = Join-Path (Split-Path -Parent $PSScriptRoot) "target"
$folder = Join-Path $root "cua-$version"
$archive = "$folder.zip"
$hash = "3CE6A9F4EFB1C27E9DEDDA8D80755B294A1D8BCAD2E854B58EDA574F8C176B82"
New-Item -ItemType Directory -Force $root | Out-Null
if (!(Test-Path -LiteralPath $archive)) {
    $url = "https://github.com/trycua/cua/releases/download/cua-driver-rs-v$version/cua-driver-rs-$version-windows-x86_64-binary.zip"
    Invoke-WebRequest -UseBasicParsing $url -OutFile $archive
}
if ((Get-FileHash $archive -Algorithm SHA256).Hash -ne $hash) { throw "Cua Driver checksum mismatch" }
if (!(Test-Path -LiteralPath $folder)) { Expand-Archive $archive $folder }
$env:CUA_DRIVER_PATH = Join-Path $folder "cua-driver.exe"
if ((& $env:CUA_DRIVER_PATH --version) -ne "cua-driver $version") { throw "Unexpected Cua Driver version" }
Write-Host "Cua Driver $version by Cua is ready at $env:CUA_DRIVER_PATH"
