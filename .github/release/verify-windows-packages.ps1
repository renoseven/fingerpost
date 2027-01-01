# SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Verify the ZIP, then install, repair, and uninstall the MSI on a disposable
# Windows runner. Run from the repository root.

param(
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory)][string]$Archive,
    [Parameter(Mandatory)][string]$Installer
)

$ErrorActionPreference = 'Stop'
$commit = git rev-parse --short HEAD
if ($LASTEXITCODE -ne 0) { throw 'Cannot determine the release commit' }
$Installer = (Resolve-Path -LiteralPath $Installer).ProviderPath
$app = Join-Path $env:LOCALAPPDATA 'Programs\fingerpost'

function Assert-PackageFiles([string]$Directory) {
    foreach ($license in 'LICENSE-MIT', 'LICENSE-APACHE', 'THIRD-PARTY-LICENSES.md') {
        $source = Get-FileHash -LiteralPath $license
        $packaged = Get-FileHash -LiteralPath (Join-Path $Directory $license)
        if ($packaged.Hash -ne $source.Hash) {
            throw "License differs from source: $license"
        }
    }
    foreach ($program in 'fingerpost', 'fingerpost-mcp') {
        $actual = & (Join-Path $Directory "$program.exe") --version
        $expected = "$program $Version ($commit)"
        if ($LASTEXITCODE -ne 0 -or ($actual -join "`n") -cne $expected) {
            throw "Expected '$expected', got '$actual'"
        }
    }
}

function Assert-PathCount([int]$Expected) {
    $path = [Environment]::GetEnvironmentVariable('Path', 'User')
    $count = @($path -split ';' -eq $app).Count
    if ($count -ne $Expected) {
        throw "Expected $Expected user PATH entries for $app, got $count"
    }
}

function Invoke-Msi([string]$Action) {
    $arguments = "$Action `"$Installer`" /qn /norestart"
    $process = Start-Process msiexec.exe -ArgumentList $arguments -Wait -PassThru
    if ($process.ExitCode -ne 0) {
        throw "msiexec $Action failed with exit code $($process.ExitCode)"
    }
}

function Test-MsiCycle([int]$OriginalCount) {
    Assert-PathCount $OriginalCount
    Invoke-Msi /i
    try {
        Assert-PackageFiles $app
        Assert-PathCount 1
        Invoke-Msi /fa
        Assert-PackageFiles $app
        Assert-PathCount 1
    } finally {
        Invoke-Msi /x
    }
    if (Test-Path -LiteralPath $app) {
        throw "$app still exists after uninstall"
    }
    Assert-PathCount $OriginalCount
}

$stage = [IO.Directory]::CreateTempSubdirectory('fingerpost-').FullName
try {
    Expand-Archive -LiteralPath $Archive -DestinationPath $stage
    Assert-PackageFiles (Join-Path $stage ([IO.Path]::GetFileNameWithoutExtension($Archive)))
} finally {
    Remove-Item -LiteralPath $stage -Recurse -Force
}

if (Test-Path -LiteralPath $app) {
    throw "Refusing to replace an existing installation at $app"
}
Test-MsiCycle 0

# An existing user entry must survive both repair and uninstall. Preserve
# unexpanded variables such as %USERPROFILE% when preparing the test.
$prefix = "$app;"
$key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
try {
    $path = $key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
    $key.SetValue('Path', $prefix + $path, 'ExpandString')
    Test-MsiCycle 1
} finally {
    $current = $key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
    if ($current.StartsWith($prefix)) {
        $key.SetValue('Path', $current.Substring($prefix.Length), 'ExpandString')
    }
    $key.Dispose()
}
