param([switch]$DeviceCode)
$ErrorActionPreference='Stop'
$flags=@('login')
if ($DeviceCode) { $flags+='--device-code' }
& "$PSScriptRoot\target\release\opendive.exe" @flags
if ($LASTEXITCODE) { throw 'Could not verify a ChatGPT session. See the message above.' }
