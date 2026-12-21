$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$dir = Join-Path $root "target\omni"
$vs = & "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (!$vs) { throw 'Install the Visual Studio C++ tools' }
$tool = Get-ChildItem "$vs\VC\Tools\MSVC" -Directory | Sort-Object Name -Descending | Select-Object -First 1
$bin = "$($tool.FullName)\bin\Hostx64\x64"
Push-Location $dir
try {
    foreach ($dll in 'llama','mtmd','ggml','ggml-base') {
        $names = & "$bin\dumpbin.exe" /nologo /exports "$dll.dll" | ForEach-Object {
            if ($_ -match '^\s+\d+\s+[0-9A-F]+\s+[0-9A-F]+\s+((?:ggml|llama|mtmd)_\w+)') { $Matches[1] }
        }
        if (!$names) {throw "No exports for $dll"}
        @("LIBRARY $dll.dll","EXPORTS") + $names | Set-Content -Encoding ascii "$dll.def"
        & "$bin\lib.exe" /nologo /machine:x64 "/def:$dll.def" "/out:$dll.lib" |Out-Null
        if ($LASTEXITCODE) {throw "Import library failed for $dll"}
    }
    & cmd.exe /d /c "call `"$vs\VC\Auxiliary\Build\vcvars64.bat`" >nul && cl /nologo /O2 /std:c++17 /EHsc /Iinclude ..\..\native\omni.cpp llama.lib mtmd.lib ggml.lib ggml-base.lib /Fe:opendive-omni.exe"
    if ($LASTEXITCODE) { throw 'Native worker build failed' }
} finally { Pop-Location }
