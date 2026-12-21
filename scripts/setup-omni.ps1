# Native Windows x64 live model. Pinned llama.cpp binary, headers and Gemma weights.
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\assets.ps1"
$dir=Join-Path (Split-Path -Parent $PSScriptRoot) 'target\omni'
New-Item -ItemType Directory -Force "$dir\include" |Out-Null
$base='https://huggingface.co/ggml-org/gemma-4-E2B-it-GGUF/resolve/2a8538c2e2d4687953a86c422c7c623cfd022880'
Get-OpenDiveAsset "$base/gemma-4-E2B-it-Q4_0.gguf" "$dir\gemma-4-E2B-it-Q4_0.gguf" '8E30DFF3AC4C8434C49A7036FA15564BDBB6044E42BF04550BF1A096AD7E6A52'
Get-OpenDiveAsset "$base/mmproj-gemma-4-E2B-it-Q8_0.gguf" "$dir\mmproj-gemma-4-E2B-it-Q8_0.gguf" '042CC2561806CD3B5CB5EFB25CAB76911E3100C43CC09D854904F921924B1429'
Get-OpenDiveAsset 'https://github.com/ggml-org/llama.cpp/releases/download/b13578/llama-b13578-bin-win-vulkan-x64.zip' "$dir\vk.zip" 'a7d0cd70095bb3253125d0c29a4db8f0424cb94f7171de1521ec4b314519e5a0'
tar.exe -xf "$dir\vk.zip" -C $dir
if ($LASTEXITCODE) {throw 'llama.cpp extraction failed'}
$headers=@{
    'ggml/include/ggml-alloc.h' = 'D759012AA9A7EC0BC9B23A690D17BB42D56D839B2131D7AC3E65D45F764EAC84'
    'ggml/include/ggml-backend.h' = '9C6AE50C00C698B4433166DC2E938863C84245A57AB2DB4C99601466D8B80482'
    'ggml/include/ggml-cpu.h' = '316279E004CDEB8E6EF78599ACB602BF79A8ABDF897FED9FD1914808C1518C6E'
    'ggml/include/ggml-opt.h' = '3586DE1BC8A934B5C72339E2B6937B0641E8F149B512231E666F67DE0736EEA2'
    'ggml/include/ggml.h' = '08E576B8622D7B44F1C790FF0B64CAA986C557E977C350A9E9DF999ECD1AC159'
    'ggml/include/gguf.h' = '108CB431B4E2C04E1FF1F1F21A8588A019DA7D1F24CECA610D0D1FF0E24769FA'
    'include/llama.h' = '159CBE46419DE02DFAAFE02D65C22664A25DDDFD3653148E7B9886B5EE70E457'
    'tools/mtmd/mtmd-helper.h' = '470F495CD4E9E4202745517BCD8C659B89C780BBE387AC3893E30E73AD7415EF'
    'tools/mtmd/mtmd.h' = '63A128F49DB876604DDAD2DDF74DCBBA260635A0D4FE9FB45E9D65EE83014E24'
}
foreach ($key in $headers.Keys) {
    Get-OpenDiveAsset "https://raw.githubusercontent.com/ggml-org/llama.cpp/b13578/$key" "$dir\include\$(Split-Path -Leaf $key)" $headers[$key]
}
& "$PSScriptRoot\build-omni.ps1"
