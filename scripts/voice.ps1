param([switch]$Execute, [switch]$HandsFree, [string]$Model = $env:WHISPER_MODEL)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $root 'target\release\openskydive.exe'
if (!(Test-Path -LiteralPath $exe)) { throw 'Build OpenSkydive in release mode first.' }
if (!$Model) {
    $Model = Join-Path $root 'target\ggml-tiny.bin'
    if (!(Test-Path -LiteralPath $Model)) {
        $cached = Get-ChildItem -Path "$HOME\.cache\huggingface\hub\models--ggerganov--whisper.cpp\snapshots\*\ggml-tiny.bin" -File -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($cached) {
            $Model = $cached.FullName
        } else {
            Write-Host 'Download Whisper Tiny (78 MB) from the whisper.cpp model repository.'
            Invoke-WebRequest -UseBasicParsing 'https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-tiny.bin' -OutFile $Model
        }
    }
    if ((Get-FileHash -LiteralPath $Model).Hash -ne 'BE07E048E1E599AD46341C8D2A135645097A538221678B7ACDD1B1919C6E1B21') { throw 'Whisper Tiny checksum mismatch.' }
}
$flags = @('voice','--whisper-model',(Resolve-Path -LiteralPath $Model).Path)
if ($Execute) { $flags += '--execute' }
if ($HandsFree) { $flags += '--hands-free' }
& $exe @flags
if ($LASTEXITCODE) { throw "Voice exited with code $LASTEXITCODE" }
