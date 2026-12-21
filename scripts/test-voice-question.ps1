param([string]$WakeWord = 'OpenDive', [ValidateSet('Orange','Blue','Green')][string]$Color = 'Orange', [switch]$ReadWord)
$ErrorActionPreference = 'Stop'
$pcm = Join-Path (Split-Path -Parent $PSScriptRoot) 'target\question-test.pcm'
Add-Type -AssemblyName System.Speech
$audio = New-Object IO.MemoryStream
$format = New-Object System.Speech.AudioFormat.SpeechAudioFormatInfo(16000,[System.Speech.AudioFormat.AudioBitsPerSample]::Sixteen,[System.Speech.AudioFormat.AudioChannel]::Mono)
$voice = New-Object System.Speech.Synthesis.SpeechSynthesizer
$voice.SetOutputToAudioStream($audio,$format)
$voice.Speak($WakeWord)
$audio.Write((New-Object byte[] 24000),0,24000)
if ($ReadWord) {
    $voice.Speak("What is the large word in the middle of my screen?")
} else {
    $voice.Speak("What color fills most of my screen?")
}
$word=Get-Random -InputObject @("ORBIT","FALCON","WILLOW","PENGUIN")
$expected=if ($ReadWord) {$word} else {$Color}
[IO.File]::WriteAllBytes($pcm,$audio.ToArray())
$voice.Dispose()
$audio.Dispose()
# Display a solid-color window so the answer must come from the captured pixels.
$code=@"
Add-Type -AssemblyName System.Windows.Forms
`$form=New-Object Windows.Forms.Form
`$form.Text='OpenDive sample'
`$form.FormBorderStyle='None'
`$form.StartPosition='Manual'
`$form.Bounds=[Windows.Forms.Screen]::PrimaryScreen.Bounds
`$form.BackColor=[Drawing.Color]::$Color
if ('$Color' -eq 'Orange') { `$form.BackColor=[Drawing.Color]::FromArgb(255,100,0) }
if ('$ReadWord' -eq 'True') {
    `$label=New-Object Windows.Forms.Label
    `$label.Dock="Fill"
    `$label.TextAlign="MiddleCenter"
    `$label.Font=New-Object Drawing.Font("Segoe UI",96,[Drawing.FontStyle]::Bold)
    `$label.ForeColor=[Drawing.Color]::White
    `$label.Text="$word"
    `$form.Controls.Add(`$label)
}
`$form.TopMost=`$true
`$form.Add_Shown({`$form.Show();`$form.Activate()})
`$timer=New-Object Windows.Forms.Timer
`$timer.Interval=45000
`$timer.Add_Tick({`$form.Close()})
`$timer.Start()
[Windows.Forms.Application]::Run(`$form)
"@
$p=Start-Process powershell -WindowStyle Hidden -ArgumentList '-NoProfile','-EncodedCommand',([Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($code))) -PassThru
try {
    Start-Sleep -Milliseconds 1600
    $p.Refresh()
    if (!$p.MainWindowHandle) { throw 'No test window' }
    $result = & "$PSScriptRoot\voice.ps1" -HandsFree -WakeWord $WakeWord -ReplayPcm $pcm
    $result
    if (!($result -match '^Wake detected') -or !($result -match "^OpenDive: .*$expected")) { throw "Expected a wake event and the answer $expected" }
} finally {
    if (!$p.HasExited) { $p.Kill() }
}
