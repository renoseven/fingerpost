# SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Run from the repository root after cargo build --release. Requires WiX 3.14.

param(
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory)][string]$Archive,
    [Parameter(Mandatory)][string]$Installer
)

$ErrorActionPreference = 'Stop'
$stage = [IO.Directory]::CreateTempSubdirectory('fingerpost-').FullName
try {
    $name = [IO.Path]::GetFileNameWithoutExtension($Archive)
    $root = Join-Path $stage $name
    New-Item -ItemType Directory -Force -Path $root, (Split-Path $Archive), (Split-Path $Installer) | Out-Null
    Copy-Item -Destination $root -LiteralPath @(
        'target/release/fingerpost.exe'
        'target/release/fingerpost-mcp.exe'
        'LICENSE-MIT'
        'LICENSE-APACHE'
        'THIRD-PARTY-LICENSES.md'
    )
    Compress-Archive -LiteralPath $root -DestinationPath $Archive -Force

    # MSI compares only the three numeric fields. Filenames and binaries keep
    # the full SemVer, including any prerelease and build metadata.
    $productVersion = ($Version -split '[-+]', 2)[0]
    $object = Join-Path $stage 'windows.wixobj'
    $candle = if ($env:WIX) { Join-Path $env:WIX 'bin/candle.exe' } else { 'candle.exe' }
    $light = if ($env:WIX) { Join-Path $env:WIX 'bin/light.exe' } else { 'light.exe' }
    & $candle -nologo -arch x64 "-dProductVersion=$productVersion" -out $object .github/release/templates/msi-product.wxs
    if ($LASTEXITCODE -ne 0) { throw "WiX compilation failed ($LASTEXITCODE)" }
    & $light -nologo -spdb -out $Installer $object
    if ($LASTEXITCODE -ne 0) { throw "WiX linking failed ($LASTEXITCODE)" }
} finally {
    Remove-Item -LiteralPath $stage -Recurse -Force
}
