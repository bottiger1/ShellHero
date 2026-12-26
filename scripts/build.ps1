# Builds the app into dist\SshTabs, ready to copy anywhere.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Push-Location $root
try {
    & "$PSScriptRoot\fetch-ghostty.ps1"
    # Shown by the About window: every library in the program, with the licence files it came with.
    $target = 'x86_64-pc-windows-msvc'
    $used = cargo tree --locked -p sshtabs -e normal --target $target --prefix none -f '{p}' |
        ForEach-Object { ($_ -split ' ')[0..1] -join ' ' } | Sort-Object -Unique
    if ($LASTEXITCODE) { throw 'Could not list the libraries.' }
    $meta = cargo metadata --locked --format-version 1 --filter-platform $target | Out-String | ConvertFrom-Json
    $texts = [ordered]@{}
    $list = foreach ($p in $meta.packages | Sort-Object name, version) {
        if ("$($p.name) v$($p.version)" -notin $used -or $p.name -like 'sshtabs*') { continue }
        "$($p.name) $($p.version)  -  $($p.license)  -  $($p.repository)"
        $dir = Split-Path $p.manifest_path
        Get-ChildItem $dir -File | Where-Object Name -match '^(LICEN[CS]E|COPYING|NOTICE|UNLICENSE)' | ForEach-Object {
            $text = [IO.File]::ReadAllText($_.FullName).Trim()
            if (-not $texts.Contains($text)) { $texts[$text] = @() }
            $texts[$text] += "$($p.name) $($p.version)"
        }
    }
    $out = New-Object Text.StringBuilder
    [void]$out.AppendLine("This program uses these libraries. Their licence texts follow the list.`r`n")
    [void]$out.AppendLine("Ghostty (libghostty-vt)  -  MIT  -  https://github.com/ghostty-org/ghostty")
    [void]$out.AppendLine("Material Icon Theme  -  MIT  -  https://github.com/material-extensions/vscode-material-icon-theme")
    $list | ForEach-Object { [void]$out.AppendLine($_) }
    $ghostty = Get-ChildItem 'third_party\ghostty-vt' -Recurse -File | Where-Object Name -match '^LICEN[CS]E'
    foreach ($file in $ghostty) { $texts[[IO.File]::ReadAllText($file.FullName).Trim()] = @('Ghostty (libghostty-vt)') }
    $texts[[IO.File]::ReadAllText("$root\third_party\material-icon-theme\LICENSE").Trim()] = @('Material Icon Theme')
    foreach ($e in $texts.GetEnumerator()) {
        [void]$out.AppendLine("`r`n$('=' * 78)`r`n$($e.Value -join ', ')`r`n$('=' * 78)`r`n")
        [void]$out.AppendLine($e.Key)
    }
    $file = Join-Path $root 'crates\app\assets\licenses.txt'
    $new = $out.ToString().Replace("`r`n", "`n")
    # Only when it changed, or everything is built again.
    if (-not (Test-Path $file) -or [IO.File]::ReadAllText($file) -cne $new) { [IO.File]::WriteAllText($file, $new) }

    cargo build --release --locked -p sshtabs --bin sshtabs
    if ($LASTEXITCODE) { throw 'The build failed.' }

    # Only the program is replaced. SshTabs.json beside it holds the saved servers.
    $dist = Join-Path $root 'dist\SshTabs'
    New-Item -ItemType Directory $dist -Force | Out-Null
    $exe = Join-Path $dist 'SshTabs.exe'
    $old = Join-Path $dist 'SshTabs.old.exe'
    Remove-Item $old -ErrorAction SilentlyContinue
    try { Copy-Item 'target\release\sshtabs.exe' $exe -Force }
    catch [IO.IOException] {
        # It is running. Windows lets a running program be renamed, not replaced.
        Move-Item $exe $old
        Copy-Item 'target\release\sshtabs.exe' $exe
        Write-Host 'SshTabs is running. Close and open it to use the new version.'
    }
    # Earlier versions needed these.
    'ghostty-vt.dll', 'THIRD-PARTY-LICENSES.txt' | ForEach-Object { Remove-Item (Join-Path $dist $_) -ErrorAction SilentlyContinue }
    Write-Host "Ready: $dist\SshTabs.exe"
} finally { Pop-Location }
