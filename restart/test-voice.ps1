$ErrorActionPreference='Stop'
Push-Location $PSScriptRoot
$prior=$env:OPENDIVE_TEST_WAV
try {
    Add-Type -AssemblyName System.Speech
    $env:OPENDIVE_TEST_WAV="$PSScriptRoot\target\chrome-speech-test.wav"
    $s=New-Object System.Speech.Synthesis.SpeechSynthesizer
    try {
        $s.SetOutputToWaveFile($env:OPENDIVE_TEST_WAV)
        $s.Speak("Open Dive, open Google Chrome.")
    } finally { $s.Dispose() }
    cargo test --release --quiet -- --include-ignored --skip real_input --skip route_around_host --test-threads=1 --nocapture
    if ($LASTEXITCODE) {throw "Voice and desktop checks failed"}
    & "$PSScriptRoot\test-input.ps1"
    & "$PSScriptRoot\test-routing.ps1"
} finally {
    $env:OPENDIVE_TEST_WAV=$prior
    Pop-Location
}
