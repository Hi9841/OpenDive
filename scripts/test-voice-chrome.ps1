$ErrorActionPreference = 'Stop'
& "$PSScriptRoot\setup-voice.ps1"
$env:CUA_DRIVER_PATH = (Resolve-Path 'target\cua-0.82.1\cua-driver.exe').Path
$env:VOICE_PCM = "$PWD\target\chrome-test.pcm"
Add-Type -AssemblyName System.Speech
$s = New-Object System.Speech.Synthesis.SpeechSynthesizer
$audio = New-Object IO.MemoryStream
$fmt = New-Object System.Speech.AudioFormat.SpeechAudioFormatInfo(16000,[System.Speech.AudioFormat.AudioBitsPerSample]::Sixteen,[System.Speech.AudioFormat.AudioChannel]::Mono)
$s.SetOutputToAudioStream($audio,$fmt)
$s.Speak("Open Google Chrome.")
$audio.Write((New-Object byte[] 32000),0,32000)
$s.Speak("Open Dive.")
$audio.Write((New-Object byte[] 288000),0,288000)
$s.Speak("Open Google Chrome.")
[IO.File]::WriteAllBytes($env:VOICE_PCM,$audio.ToArray())
$s.Dispose()
$audio.Dispose()
cargo test --release -p opendive-cli --bin opendive chrome_after_wake -- --ignored --nocapture
if ($LASTEXITCODE) {throw 'Chrome voice test failed'}
if (!(Get-Process chrome -ErrorAction SilentlyContinue | Where-Object MainWindowHandle -ne 0)) {throw 'No Chrome window'}
