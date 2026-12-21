param([switch]$Execute, [switch]$HandsFree, [string]$Model = $env:PARAKEET_MODEL)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $root 'target\release\openskydive.exe'
if (!(Test-Path -LiteralPath $exe)) { throw 'Build OpenSkydive in release mode first.' }
& "$PSScriptRoot\setup-voice.ps1" -Model $Model
$flags = @('voice','--parakeet-model',$env:PARAKEET_MODEL)
if ($Execute) { $flags += '--execute' }
if ($HandsFree) { $flags += '--hands-free' }
& $exe @flags
if ($LASTEXITCODE) { throw "Voice exited with code $LASTEXITCODE" }
