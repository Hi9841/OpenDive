param([string]$Model = $env:PARAKEET_MODEL, [switch]$HandsFree)
$ErrorActionPreference = "Stop"
& "$PSScriptRoot\setup-voice.ps1" -Model $Model
$driver = Join-Path (Split-Path -Parent $PSScriptRoot) "target\cua-0.82.1\cua-driver.exe"
if (!$env:CUA_DRIVER_PATH -and (Test-Path -LiteralPath $driver)) { $env:CUA_DRIVER_PATH = $driver }
$env:VOICE_PCM = "$PWD\target\voice-click.pcm"
Add-Type -AssemblyName System.Speech
$s = New-Object System.Speech.Synthesis.SpeechSynthesizer
$stream = New-Object IO.MemoryStream
$fmt = New-Object System.Speech.AudioFormat.SpeechAudioFormatInfo(16000,[System.Speech.AudioFormat.AudioBitsPerSample]::Sixteen,[System.Speech.AudioFormat.AudioChannel]::Mono)
$s.SetOutputToAudioStream($stream,$fmt)
if ($HandsFree) {
    $env:VOICE_FREE_TEST = "1"
    $s.Speak("Skydive, click settings.")
} else {
    $env:VOICE_FREE_TEST = $null
    $s.Speak("Click settings.")
}
[IO.File]::WriteAllBytes($env:VOICE_PCM,$stream.ToArray())
$s.Dispose()
$stream.Dispose()
cargo test --release -p opendive-cli --bin opendive --no-run
if ($LASTEXITCODE) {throw "Build failed"}
$code=@"
Add-Type -AssemblyName System.Windows.Forms
`$f=New-Object Windows.Forms.Form
`$f.Add_Shown({`$f.Show();`$f.Activate()})
`$f.Text='Skydive isolated fixture 0'
`$b=New-Object Windows.Forms.Button
`$b.Text='Settings'
`$script:clicks=0
`$b.Add_Click({`$script:clicks++; `$f.Text='Skydive isolated fixture '+`$script:clicks})
`$f.Controls.Add(`$b)
[Windows.Forms.Application]::Run(`$f)
"@
$p=Start-Process powershell -WindowStyle Hidden -ArgumentList '-NoProfile','-EncodedCommand',([Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($code))) -PassThru
try {
    Start-Sleep -Milliseconds 1800
    $p.Refresh()
    $env:VOICE_HWND=$p.MainWindowHandle.ToInt64().ToString()
    if ($env:VOICE_HWND -eq '0') {throw "Fixture did not start"}
    cargo test --release -p opendive-cli --bin opendive voice_click_fixture -- --ignored --nocapture
    if ($LASTEXITCODE) {throw "Click benchmark failed"}
} finally {if(!$p.HasExited){$p.Kill()}}
