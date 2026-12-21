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
$dir="$env:LOCALAPPDATA\OpenDive\parakeet-redux"
New-Item -ItemType Directory -Force $dir,"$PSScriptRoot\target\adapter" |Out-Null
$files=@{
'config.json'='503C653B2E3BB788ADBCB04F5ABDEE532D958686564081BAEED133FF10143F6E'
'model.safetensors'='78EC25733EE0D0C1586D1346FC86DB9D0C2E436E3A8AB1D32A82D1BB8F848D21'
'ternary.json'='1221C6D3CE901FFE09C089DA758A8DB8B76189F80CFF41C5AFC244FC61E2051D'
'tokenizer.json'='BD321B096832A3F270BD3B2A88823957920F1A5C5ADA71114A26EA729D0CBE91'
}
foreach ($file in $files.Keys) {
    Install-Asset "$dir\$file" "https://huggingface.co/moondream/parakeet-redux/resolve/2bf128600aac4b16946f7ed8372e56117fe5e23b/$file" $files[$file] "$HOME\trit\models\parakeet-redux\$file"
}
$archive="$PSScriptRoot\target\adapter.tgz"
Install-Asset $archive 'https://registry.npmjs.org/@zed-industries/codex-acp-win32-x64/-/codex-acp-win32-x64-0.16.0.tgz' '45D74B3C19EC6CC24373ED17219E087184C613F20F6A13B99AE31325EFD254FD'
$binary="$PSScriptRoot\target\adapter\package\bin\codex-acp.exe"
if (!(Test-Path $binary) -or (Get-FileHash $binary).Hash -ne '9074F7C8B278BBDF771215BC3C2816686FEB3AA155AD165F62BB8010C314DA33') {
    tar.exe -xzf $archive -C "$PSScriptRoot\target\adapter"
    if ($LASTEXITCODE) {throw 'Adapter extraction failed'}
}
Push-Location $PSScriptRoot
try {
    forge build --release --locked --quiet
    if ($LASTEXITCODE) {throw 'Build failed'}
} finally {Pop-Location}
