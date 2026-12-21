function Get-OpenDiveAsset($url, $path, $sha) {
    if (!(Test-Path -LiteralPath $path)) {
        Write-Host "Downloading $(Split-Path -Leaf $path)"
        curl.exe -fLsS --retry 2 $url -o "$path.part"
        if ($LASTEXITCODE) { throw "Download failed for $url" }
        if ((Get-FileHash -LiteralPath "$path.part").Hash -ne $sha) { throw "Checksum mismatch for $path" }
        Move-Item -LiteralPath "$path.part" -Destination $path
    } elseif ((Get-FileHash -LiteralPath $path).Hash -ne $sha) { throw "Checksum mismatch for $path" }
}
