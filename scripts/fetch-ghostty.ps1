# Downloads Ghostty's official prebuilt terminal library and checks it before unpacking.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$version = '1.1.0'
$sha256 = '60682358c929102311e06f73581359bbf2f14deeb6aa146ceb56d013755a2d7c'
$name = "ghostty-vt-$version-x86_64-windows-gnu.zip"
$root = Split-Path $PSScriptRoot -Parent
$dest = Join-Path $root 'third_party\ghostty-vt'
$stamp = Join-Path $dest '.sha256'
if ((Test-Path $stamp) -and ((Get-Content $stamp -Raw).Trim() -eq $sha256)) { Write-Host 'Ghostty library already present.'; exit 0 }
$tmp = Join-Path ([IO.Path]::GetTempPath()) ("ghostty-vt-" + [guid]::NewGuid())
New-Item -ItemType Directory $tmp | Out-Null
try {
    $zip = Join-Path $tmp $name
    Invoke-WebRequest "https://release.files.ghostty.org/libghostty-vt/$version/$name" -OutFile $zip -UseBasicParsing
    $actual = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
    if ($actual -ne $sha256) { throw "Checksum mismatch: expected $sha256, got $actual" }
    New-Item -ItemType Directory $dest -Force | Out-Null
    Expand-Archive $zip -DestinationPath $dest -Force
    Set-Content $stamp $sha256
    Write-Host "Ghostty library $version ready."
} finally { Remove-Item $tmp -Recurse -Force }
