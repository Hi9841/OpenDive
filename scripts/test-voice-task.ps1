param([switch]$Live, [string]$VisionModel = "gemma-4-e2b-live")
$ErrorActionPreference = 'Stop'
& "$PSScriptRoot\setup-voice.ps1"
$env:OPENDIVE_VISION_MODEL = $VisionModel
$env:CUA_DRIVER_PATH = (Resolve-Path 'target\cua-0.82.1\cua-driver.exe').Path
$env:VOICE_PCM = "$PWD\target\task-test.pcm"
$env:VOICE_EXPECTED = Get-Random -InputObject @('FALCON','ORBIT','PENGUIN','WILLOW')
Add-Type -AssemblyName System.Speech
$s = New-Object System.Speech.Synthesis.SpeechSynthesizer
$audio = New-Object IO.MemoryStream
$fmt = New-Object System.Speech.AudioFormat.SpeechAudioFormatInfo(16000,[System.Speech.AudioFormat.AudioBitsPerSample]::Sixteen,[System.Speech.AudioFormat.AudioChannel]::Mono)
$s.SetOutputToAudioStream($audio,$fmt)
$s.Speak("Open Dive.")
$audio.Write((New-Object byte[] 32000),0,32000)
if ($Live) {
    $s.Speak("Maximize this window then restore this window then maximize this window then restore this window.")
} else {
    $s.Speak("Take over and click the visible button on each screen until you see the result and tell me the final word.")
}
[IO.File]::WriteAllBytes($env:VOICE_PCM,$audio.ToArray())
if ($Live) {
    $env:STOP_PCM="$PWD\target\stop-test.pcm"
    $audio.SetLength(0)
    $audio.Position=0
    $s.Speak("Stop!")
    [IO.File]::WriteAllBytes($env:STOP_PCM,$audio.ToArray())
}
$s.Dispose()
$audio.Dispose()
cargo test --release -p opendive-cli --bin opendive --no-run --quiet
if ($LASTEXITCODE) { throw 'Build failed' }
$code=@"
Add-Type -AssemblyName System.Windows.Forms
`$f=New-Object Windows.Forms.Form
`$f.WindowState='Maximized'
`$f.FormBorderStyle='None'
`$f.TopMost=`$true
`$f.BackColor='White'
`$f.Text='OpenDive test 0'
`$b=New-Object Windows.Forms.Button
`$b.Font=New-Object Drawing.Font('Segoe UI',48)
`$b.Size=New-Object Drawing.Size(600,200)
`$b.Text=Get-Random -InputObject @('Next','Details','Settings')
`$f.Controls.Add(`$b)
`$f.Add_Shown({`$f.Show();`$b.Left=(`$f.Width-600)/2;`$b.Top=(`$f.Height-200)/2;`$f.Activate()})
`$b.Add_Click({
    if (`$f.Text -eq 'OpenDive test 0') {
        `$f.Text='OpenDive test 1'
        `$b.Text=Get-Random -InputObject @('About','View','General')
    } else {
        `$f.Text='OpenDive test 2'
        `$b.Visible=`$false
        `$label=New-Object Windows.Forms.Label
        `$label.Text='Result: $env:VOICE_EXPECTED'
        `$label.TextAlign='MiddleCenter'
        `$label.Font=`$b.Font
        `$label.Dock='Fill'
        `$f.Controls.Add(`$label)
    }
})
`$timer=New-Object Windows.Forms.Timer
`$timer.Interval=120000
`$timer.Add_Tick({`$f.Close()})
`$timer.Start()
[Windows.Forms.Application]::Run(`$f)
"@
if ($Live) {
    $code=$code.Replace("WindowState='Maximized'","WindowState='Normal'").Replace("FormBorderStyle='None'","FormBorderStyle='Sizable'")
}
$p=Start-Process powershell -WindowStyle Hidden -ArgumentList '-NoProfile','-EncodedCommand',([Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($code))) -PassThru
try {
    for ($i=0;$i -lt 60;$i++) {
        Start-Sleep -Milliseconds 150
        $p.Refresh()
        if ($p.MainWindowHandle -ne [IntPtr]::Zero) {break}
    }
    if ($p.MainWindowHandle -eq [IntPtr]::Zero) {throw 'No test window'}
    $env:VOICE_HWND=$p.MainWindowHandle.ToInt64().ToString()
    $test=if ($Live) {"live_overlap_fixture"} else {"autonomous_voice_fixture"}
    $expected=if ($Live) {"OpenDive test 0"} else {"OpenDive test 2"}
    cargo test --release -p opendive-cli --bin opendive $test -- --ignored --nocapture
    $p.Refresh()
    if ($LASTEXITCODE -or $p.MainWindowTitle -ne $expected) {throw "Task failed at $($p.MainWindowTitle)"}
} finally {
    if (!$p.HasExited) { $p.Kill() }
}
