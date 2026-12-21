$ErrorActionPreference='Stop'
& "$PSScriptRoot\target\release\opendive.exe" login
if ($LASTEXITCODE) { throw 'ChatGPT sign-in failed' }
