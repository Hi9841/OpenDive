# Check that the same local model attends to the sound and the image separately.
$ErrorActionPreference = 'Stop'
$dir = Join-Path (Split-Path -Parent $PSScriptRoot) 'target\omni'
Add-Type -AssemblyName System.Drawing
Add-Type -AssemblyName System.Speech
$bitmap = [Drawing.Bitmap]::new(800,450)
$graphics = [Drawing.Graphics]::FromImage($bitmap)
$font = [Drawing.Font]::new('Arial',68)
$image = [IO.MemoryStream]::new()
$audio = [IO.MemoryStream]::new()
$speaker = New-Object System.Speech.Synthesis.SpeechSynthesizer
try {
    $graphics.Clear([Drawing.Color]::White)
    $graphics.DrawString('FALCON',$font,[Drawing.Brushes]::Black,130,140)
    $bitmap.Save($image,[Drawing.Imaging.ImageFormat]::Jpeg)
    $jpeg = $image.ToArray()
    $format = New-Object System.Speech.AudioFormat.SpeechAudioFormatInfo(16000,[System.Speech.AudioFormat.AudioBitsPerSample]::Sixteen,[System.Speech.AudioFormat.AudioChannel]::Mono)
    $speaker.SetOutputToAudioStream($audio,$format)
    $speaker.Speak('Stop!')
    $pcm = $audio.ToArray()
} finally {
    $speaker.Dispose()
    $audio.Dispose()
    $image.Dispose()
    $font.Dispose()
    $graphics.Dispose()
    $bitmap.Dispose()
}
$p = New-Object Diagnostics.Process
$p.StartInfo.FileName = "$dir\opendive-omni.exe"
$p.StartInfo.WorkingDirectory = $dir
$p.StartInfo.UseShellExecute = $false
$p.StartInfo.CreateNoWindow = $true
$p.StartInfo.RedirectStandardInput = $true
$p.StartInfo.RedirectStandardOutput = $true
$p.StartInfo.RedirectStandardError = $true
$null = $p.Start()
$log = $p.StandardError.ReadToEndAsync()
try {
    if ($p.StandardOutput.ReadLine() -ne 'ready') {throw 'Live model failed to start'}
    $writer = [IO.BinaryWriter]::new($p.StandardInput.BaseStream)
    $position = 0
    $questions = @('Transcribe the speech in the audio clip verbatim. Ignore the image.', 'Read only the word printed in the picture. Ignore the speech.')
    foreach ($i in 0,1,0,1) {
        $prompt = [Text.Encoding]::UTF8.GetBytes($questions[$i])
        $writer.Write([int]$jpeg.Length)
        $writer.Write(16000)
        $writer.Write([int]$prompt.Length)
        $writer.Write(1)
        $writer.Write($jpeg)
        for ($j=0; $j -lt 32000; $j+=2) {
            $writer.Write([single]([BitConverter]::ToInt16($pcm,$j)/32768.0))
        }
        $writer.Write($prompt)
        $writer.Flush()
        $line = $p.StandardOutput.ReadLine()
        $line
        $pos,$vision,$sound,$answer = $line -split ' ',4
        if ([int]$pos -le $position -or [int]$vision -le 0 -or [int]$sound -le 0) { throw 'Missing multimodal evaluation' }
        $position = [int]$pos
        if ($answer.TrimEnd('.') -ne @('Stop','FALCON')[$i]) {throw 'Wrong modality or answer'}
    }
} finally {
    $p.StandardInput.Close()
    if (!$p.WaitForExit(5000)) { $p.Kill() }
    $p.Dispose()
}
