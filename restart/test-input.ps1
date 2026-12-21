$ErrorActionPreference='Stop'
$code=@"
Add-Type -AssemblyName System.Windows.Forms
`$f=New-Object Windows.Forms.Form
`$f.Text='OpenDive first field'
`$f.TopMost=`$true
`$f.StartPosition='CenterScreen'
`$a=New-Object Windows.Forms.TextBox
`$b=New-Object Windows.Forms.TextBox
`$b.Top=60
`$b.TabIndex=1
`$f.Controls.AddRange(@(`$a,`$b))
`$b.Add_Enter({`$f.Text='OpenDive second field'})
`$f.Add_Shown({`$f.Show();`$f.Activate();`$a.Focus()})
[Windows.Forms.Application]::Run(`$f)
"@
$oldPid=$env:OPENDIVE_TEST_PID
$prior=$env:OPENDIVE_FIXTURE
$p=Start-Process powershell -WindowStyle Hidden -ArgumentList '-NoProfile','-EncodedCommand',([Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($code))) -PassThru
try {
    for ($i=0;$i -lt 40;$i++) {
        Start-Sleep -Milliseconds 100
        $p.Refresh()
        if ($p.MainWindowTitle -eq 'OpenDive first field') {break}
    }
    if ($p.MainWindowTitle -ne 'OpenDive first field') {throw 'Test window missing'}
    $env:OPENDIVE_FIXTURE=$p.MainWindowHandle.ToInt64().ToString()
    $env:OPENDIVE_TEST_PID=$p.Id.ToString()
    cargo test --manifest-path "$PSScriptRoot\Cargo.toml" --release --quiet real_input -- --ignored --nocapture
    if ($LASTEXITCODE) {throw 'Input test failed'}
} finally {
    if (!$p.HasExited) {$p.Kill()}
    $env:OPENDIVE_TEST_PID=$oldPid
    $env:OPENDIVE_FIXTURE=$prior
}
