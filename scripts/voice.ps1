param([ValidateSet("gemma-4-e2b-live","qwen2.5vl:7b","qwen3-vl:4b-instruct")][string]$VisionModel, [ValidateRange(300,5000)][int]$SilenceMs = 850, [string]$WakeWord = $env:OPENDIVE_WAKE_WORD, [string]$ReplayPcm, [switch]$Execute, [switch]$HandsFree, [string]$Model = $env:PARAKEET_MODEL)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $root 'target\release\opendive.exe'
if (!(Test-Path -LiteralPath $exe)) { throw 'Build OpenDive in release mode first.' }
& "$PSScriptRoot\setup-voice.ps1" -Model $Model
$flags = @('voice','--silence-ms',$SilenceMs.ToString(),'--parakeet-model',$env:PARAKEET_MODEL)
if ($WakeWord) { $flags += @("--wake-word", $WakeWord) }
if ($ReplayPcm) { $flags += @("--replay-pcm", $ReplayPcm) }
if ($Execute) { $flags += '--execute' }
if ($HandsFree) { $flags += '--hands-free' }
$prior = $env:OPENDIVE_VISION_MODEL
try {
    if ($HandsFree -and !$ReplayPcm -and !$VisionModel -and !$prior) { $VisionModel = "gemma-4-e2b-live" }
    if ($VisionModel -eq "gemma-4-e2b-live") {
        if (!$HandsFree -or $ReplayPcm) {throw "Gemma live requires a hands-free microphone session"}
        if (!(Test-Path -LiteralPath "$root\target\omni\opendive-omni.exe")) { & "$PSScriptRoot\setup-omni.ps1" }
    }
    if ($VisionModel) { $env:OPENDIVE_VISION_MODEL = $VisionModel }
    & $exe @flags
    if ($LASTEXITCODE) { throw "Voice exited with code $LASTEXITCODE" }
} finally {
    $env:OPENDIVE_VISION_MODEL = $prior
}
