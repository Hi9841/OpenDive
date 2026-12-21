$ErrorActionPreference='Stop'
$marker=Join-Path $env:TEMP ("opendive-"+[guid]::NewGuid().ToString()+".txt")
$code=@'
Add-Type -AssemblyName System.Windows.Forms
$app=New-Object Windows.Forms.Form
$app.Text='Routing target'
$app.KeyPreview=$true
$app.Add_KeyDown({
    if ($_.KeyCode -eq 'F11') {
        $app.Width+=100
        $app.Text='Routing result '+(++$script:actions)
    }
    if ($_.KeyCode -eq 'F8') {$app.Text='Unexpected approval'}
})
$hostForm=New-Object Windows.Forms.Form
$hostForm.Text='OpenDive voice console'
$hostForm.KeyPreview=$true
$hostForm.Add_KeyDown({$hostForm.Text='Incorrect input target'})
$app.Add_Shown({
    $app.Show()
    $hostForm.Show()
    $hostForm.Activate()
    [IO.File]::WriteAllLines($env:OPENDIVE_MARKER,@($hostForm.Handle.ToInt64().ToString(),$app.Handle.ToInt64().ToString()))
})
[Windows.Forms.Application]::Run($app)
'@
$env:OPENDIVE_MARKER=$marker
$p=Start-Process powershell -WindowStyle Hidden -ArgumentList '-NoProfile','-EncodedCommand',([Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($code))) -PassThru
try {
    for ($i=0;$i -lt 60 -and !(Test-Path $marker);$i++) {Start-Sleep -Milliseconds 100}
    $handles=Get-Content -LiteralPath $marker
    $env:OPENDIVE_HOST=$handles[0]
    $env:OPENDIVE_APP=$handles[1]
    $env:OPENDIVE_ROUTING_PID=$p.Id.ToString()
    cargo test --manifest-path "$PSScriptRoot\Cargo.toml" --release --quiet route_around_host -- --ignored --nocapture
    if ($LASTEXITCODE) {throw 'Routing check failed'}
} finally {
    if (!$p.HasExited) {$p.Kill()}
    if (Test-Path $marker) {Remove-Item -LiteralPath $marker}
    $env:OPENDIVE_MARKER=$env:OPENDIVE_HOST=$env:OPENDIVE_APP=$env:OPENDIVE_ROUTING_PID=$null
}
