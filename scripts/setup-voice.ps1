param([string]$Model = $env:PARAKEET_MODEL)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$target = Join-Path $root 'target'
New-Item -ItemType Directory -Force $target | Out-Null
function Get-OpenDiveAsset($url, $path, $sha) {
    if (!(Test-Path -LiteralPath $path)) {
        Write-Host "Downloading $(Split-Path -Leaf $path)"
        curl.exe -fLsS --retry 2 $url -o "$path.part"
        if ($LASTEXITCODE) { throw "Download failed for $url" }
        if ((Get-FileHash -LiteralPath "$path.part").Hash -ne $sha) { throw "Checksum mismatch for $path" }
        Move-Item -LiteralPath "$path.part" -Destination $path
    } elseif ((Get-FileHash -LiteralPath $path).Hash -ne $sha) { throw "Checksum mismatch for $path" }
}
$revision = '12905fe4f1766394867ef901b8ef4673a1f4fe2b'
if (!$Model) {
    $Model = "$HOME\.cache\huggingface\hub\models--istupakov--parakeet-tdt-0.6b-v3-onnx\snapshots\$revision"
    $files = @{
        'config.json' = 'EAAB520009B972FB278A2ECDADB80661031AAC7D14CDA8B23B6A89EEFE1DDD1C'
        'decoder_joint-model.int8.onnx' = 'F47653B884DF8E3FF8FB8153140398C2E3CBC76EF90D1265E2051041E6822C2C'
        'encoder-model.int8.onnx' = 'E8D4AD9E39F32D3FA75D7B688BD125FB9E4E471F84EF633254D8407982C80642'
        'vocab.txt' = 'D58544679EA4BC6AC563D1F545EB7D474BD6CFA467F0A6E2C1DC1C7D37E3C35D'
    }
    if (($files.Keys | Where-Object { !(Test-Path -LiteralPath "$Model\$_") }) -or (Test-Path "$Model\encoder*.onnx" -Exclude '*.int8.onnx')) {
        $Model = Join-Path $target 'parakeet-v3-int8'
        New-Item -ItemType Directory -Force $Model | Out-Null
    }
    foreach ($file in $files.Keys) {
        Get-OpenDiveAsset "https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx/resolve/$revision/$file" "$Model\$file" $files[$file]
    }
}
$env:PARAKEET_MODEL = (Resolve-Path -LiteralPath $Model).Path
$ort = "$target\ort\onnxruntime-win-x64-1.31.1\lib\onnxruntime.dll"
if (!(Test-Path -LiteralPath $ort)) {
    Get-OpenDiveAsset 'https://github.com/microsoft/onnxruntime/releases/download/v1.31.1/onnxruntime-win-x64-1.31.1.zip' "$target\ort.zip" '5869e26bb25314375f2d5ef1877e3ea06b1543d6c710e6e4a1ec2f7177ab4b2c'
    Expand-Archive "$target\ort.zip" "$target\ort"
}
if ((Get-FileHash $ort).Hash -ne 'CB2FA518B18356617F6F9F460C012501DA2819EC7E5C1D80BD8F5DE20492DB0C') { throw 'Unexpected ONNX Runtime DLL' }
$env:ORT_DYLIB_PATH = $ort
