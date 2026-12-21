$ErrorActionPreference='Stop'
function Install-Asset($path,$url,$hash,$local) {
    if ((Test-Path -LiteralPath $path) -and (Get-FileHash $path).Hash -eq $hash) {return}
    if ($local -and (Test-Path -LiteralPath $local) -and (Get-FileHash $local).Hash -eq $hash) {
        Copy-Item -LiteralPath $local -Destination "$path.partial"
    } else {
        curl.exe -fLsS --retry 3 $url -o "$path.partial"
        if ($LASTEXITCODE) {throw "Download failed for $path"}
    }
    if ((Get-FileHash "$path.partial").Hash -ne $hash) {throw "Checksum mismatch for $path"}
    Move-Item -LiteralPath "$path.partial" -Destination $path -Force
}
& "$PSScriptRoot\..\scripts\setup-cua.ps1"
$dir="$env:LOCALAPPDATA\OpenDive\parakeet-redux"
New-Item -ItemType Directory -Force $dir,"$PSScriptRoot\target\bridge" |Out-Null
$files=@{
'config.json'='503C653B2E3BB788ADBCB04F5ABDEE532D958686564081BAEED133FF10143F6E'
'model.safetensors'='78EC25733EE0D0C1586D1346FC86DB9D0C2E436E3A8AB1D32A82D1BB8F848D21'
'ternary.json'='1221C6D3CE901FFE09C089DA758A8DB8B76189F80CFF41C5AFC244FC61E2051D'
'tokenizer.json'='BD321B096832A3F270BD3B2A88823957920F1A5C5ADA71114A26EA729D0CBE91'
}
foreach ($file in $files.Keys) {
    Install-Asset "$dir\$file" "https://huggingface.co/moondream/parakeet-redux/resolve/2bf128600aac4b16946f7ed8372e56117fe5e23b/$file" $files[$file] "$HOME\trit\models\parakeet-redux\$file"
}
$q8="parakeet-unified-en-0.6b-Q8_0.gguf"
$voice="$env:LOCALAPPDATA\OpenDive\parakeet-unified-en-0.6b-q8_0"
New-Item -ItemType Directory -Force $voice | Out-Null
Install-Asset "$voice\$q8" "https://huggingface.co/handy-computer/parakeet-unified-en-0.6b-gguf/resolve/843b1b175ace04f5a89d379c79e2518c0d065b25/$q8" "4B50B6DD862BF6E346929AAF4F5EAACEC003BFA3F56462D6C874B41EF2F38795" "$HOME\trit\models\parakeet-unified-en-0.6b-q8_0\$q8"
$archive="$PSScriptRoot\target\bridge.tgz"
Install-Asset $archive 'https://registry.npmjs.org/@baldaworks/codex-acp-win32-x64/-/codex-acp-win32-x64-1.13.0.tgz' 'C81A9F8B9170476A579F90D0F0975A8C57DBA4EB229D995D66B924F8A56CF6BC'
$binary="$PSScriptRoot\target\bridge\package\bin\codex-acp.exe"
if (!(Test-Path $binary) -or (Get-FileHash $binary).Hash -ne 'FB39EBCC15863B7C12ACEB4ED9CD449B9DBA5AB4A552EF2303C1262182D1F677') {
    tar.exe -xzf $archive -C "$PSScriptRoot\target\bridge"
    if ($LASTEXITCODE) {throw 'Adapter extraction failed'}
}
Push-Location $PSScriptRoot
try {
    forge build --release --locked --quiet
    if ($LASTEXITCODE) {throw 'Build failed'}
} finally {Pop-Location}
