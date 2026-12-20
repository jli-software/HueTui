# HueTui installer for Windows
#   irm https://raw.githubusercontent.com/jli-software/HueTui/main/install.ps1 | iex
# Options: $env:HUETUI_VERSION = 'v0.1.0'   $env:HUETUI_INSTALL_DIR = 'C:\Tools'

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue' # otherwise downloads crawl

$repo = 'jli-software/HueTui'
$asset = 'huetui-windows-x64.exe'
$dir = if ($env:HUETUI_INSTALL_DIR) { $env:HUETUI_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Programs\huetui' }
if (-not [Environment]::Is64BitOperatingSystem) { throw 'huetui needs 64-bit Windows.' }
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

$version = if ($env:HUETUI_VERSION) { $env:HUETUI_VERSION }
           else { (Invoke-RestMethod "https://api.github.com/repos/$repo/releases/latest").tag_name }
$base = "https://github.com/$repo/releases/download/$version"

$tmp = Join-Path ([IO.Path]::GetTempPath()) ('huetui-' + [guid]::NewGuid())
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    Write-Host "Downloading huetui $version ..."
    $file = Join-Path $tmp $asset
    $sums = Join-Path $tmp 'SHA256SUMS'
    Invoke-WebRequest -Uri "$base/$asset" -OutFile $file -UseBasicParsing
    Invoke-WebRequest -Uri "$base/SHA256SUMS" -OutFile $sums -UseBasicParsing
    $want = Get-Content $sums | ForEach-Object {
        $parts = $_ -split '\s+'
        if ($parts[1] -in @($asset, "*$asset")) { $parts[0] }
    } | Select-Object -First 1
    $have = (Get-FileHash $file -Algorithm SHA256).Hash
    if (-not $want -or $want -ne $have) { throw 'Checksum mismatch, nothing installed.' }

    New-Item -ItemType Directory -Path $dir -Force | Out-Null
    $target = Join-Path $dir 'huetui.exe'
    $first = -not (Test-Path $target)
    Get-ChildItem $dir -Filter 'huetui.exe.*.old' | Remove-Item -Force -ErrorAction SilentlyContinue
    if (Test-Path $target) {
        # a running exe cannot be overwritten, but renamed
        Rename-Item $target "huetui.exe.$(Get-Date -Format 'yyyyMMddHHmmss').old"
    }
    Copy-Item $file $target
    Write-Host "Installed: $target"
}
finally {
    Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
}

$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
if (($userPath -split ';') -notcontains $dir) {
    [Environment]::SetEnvironmentVariable('Path', ((@($userPath, $dir) | Where-Object { $_ }) -join ';'), 'User')
}
if (($env:Path -split ';') -notcontains $dir) { $env:Path = "$env:Path;$dir" }
if ($first -and [Environment]::UserInteractive -and -not [Console]::IsInputRedirected) {
    if ((Read-Host 'Connect your Hue Bridge now? [Y/n]') -notmatch '^\s*n') {
        & $target pair
        if ($LASTEXITCODE -ne 0) { Write-Host 'Not connected yet. Try again with: huetui pair' }
    }
}
Write-Host 'Start with: huetui'
