# Build loupe-term for one Windows MSVC target and package it for release:
# checks/generated/windows-release/TARGET/loupe-VERSION-TARGET.zip and SHA256SUMS beside it.
# The archive unpacks into one folder holding loupe-term.exe, install.ps1, LICENSE,
# THIRD-PARTY-NOTICES.md, README and BUILD-INFO. Nothing is published. PowerShell 5.1 and 7+.
Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'

function Fail([string]$Message) {
    [System.Console]::Error.WriteLine($Message)
    exit 1
}

$Target = ''
foreach ($arg in $args) {
    if ($arg -ieq '-Target' -or $arg -ieq '--target') {
        continue
    }
    if ($arg -imatch '^-{1,2}target=(.+)$') {
        $Target = $Matches[1]
        continue
    }
    if ([string]::IsNullOrWhiteSpace($Target)) {
        $Target = [string]$arg
    } else {
        Fail "Unknown argument: $arg (usage: package-windows.ps1 -Target x86_64-pc-windows-msvc)"
    }
}
if ($Target -ne 'x86_64-pc-windows-msvc' -and $Target -ne 'aarch64-pc-windows-msvc') {
    Fail 'Usage: package-windows.ps1 -Target x86_64-pc-windows-msvc|aarch64-pc-windows-msvc'
}

$root = Split-Path -Parent (Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path))
Set-Location $root
foreach ($tool in @('cargo', 'rustc', 'git')) {
    if ($null -eq (Get-Command $tool -ErrorAction SilentlyContinue)) {
        Fail "Missing required tool: $tool"
    }
}
if ([System.Environment]::OSVersion.Platform -ne [System.PlatformID]::Win32NT) {
    Fail 'Windows is required for the MSVC release build'
}

$metadataText = (& cargo metadata --locked --no-deps --format-version 1 | Out-String)
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}
$metadata = $metadataText | ConvertFrom-Json
$version = ''
foreach ($package in $metadata.packages) {
    if ($package.name -eq 'loupe-term') {
        $version = $package.version
    }
}
if ([string]::IsNullOrWhiteSpace($version)) {
    Fail 'Could not read the loupe-term version from cargo metadata'
}

$out = Join-Path (Join-Path $root 'checks\generated') "windows-release\$Target"
# Windows PowerShell 5.1's Join-Path takes one child at a time; the literal above is a
# Windows relative path when this script runs on Windows, which is the only supported host.
$folder = "loupe-$version-$Target"
$archive = "$folder.zip"
if (Test-Path -LiteralPath (Join-Path $out $folder)) {
    Remove-Item -LiteralPath (Join-Path $out $folder) -Recurse -Force
}
if (Test-Path -LiteralPath (Join-Path $out $archive)) {
    Remove-Item -LiteralPath (Join-Path $out $archive) -Force
}
New-Item -ItemType Directory -Force -Path (Join-Path $out $folder) | Out-Null

$env:CARGO_TARGET_DIR = Join-Path (Join-Path $root 'checks\generated') "windows-release\target"
& cargo build --release --locked -p loupe-term --target $Target
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}
$binary = Join-Path (Join-Path (Join-Path $env:CARGO_TARGET_DIR $Target) 'release') 'loupe-term.exe'
if (-not (Test-Path -LiteralPath $binary -PathType Leaf)) {
    Fail "The build did not produce $binary"
}

Copy-Item -LiteralPath $binary -Destination (Join-Path (Join-Path $out $folder) 'loupe-term.exe')
foreach ($file in @('install.ps1', 'LICENSE', 'THIRD-PARTY-NOTICES.md')) {
    Copy-Item -LiteralPath (Join-Path $root $file) -Destination (Join-Path (Join-Path $out $folder) $file)
}

$readme = @"
Loupe $version for Windows ($Target)

Install for the current user, from this folder, in PowerShell:

  powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 --binary .\loupe-term.exe

Remove it again:

  powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 --uninstall

THIRD-PARTY-NOTICES.md contains third-party notices.

BUILD-INFO says which commit this was built from and what Windows runtime it needs.
"@
[System.IO.File]::WriteAllText((Join-Path (Join-Path $out $folder) 'README'), $readme)

$commit = (& git rev-parse HEAD | Out-String).Trim()
$dirty = 'clean'
if (-not [string]::IsNullOrWhiteSpace((& git status --porcelain --untracked-files=normal | Out-String))) {
    $dirty = 'dirty'
}
$rustc = (& rustc -vV | Out-String).Trim()
# Rust's MSVC targets link the C runtime dynamically by default. Microsoft documents UCRT as
# an operating-system component in Windows 10 and later; VCRUNTIME140 is supplied by the
# Microsoft Visual C++ Redistributable. Source: https://learn.microsoft.com/en-us/cpp/windows/universal-crt-deployment
$buildInfo = @"
Commit: $commit
Working tree: $dirty
$rustc
Target: $Target
Runtime: Rust MSVC default dynamic CRT. Requires Windows 10 or later for the Universal CRT (UCRT), plus the Microsoft Visual C++ Redistributable when VCRUNTIME140.dll is not already installed.
TODO(windows-verify): inspect the exact PE import table of a real MSVC artifact on Windows and replace this broad requirement with the measured DLL list.
"@
[System.IO.File]::WriteAllText((Join-Path (Join-Path $out $folder) 'BUILD-INFO'), $buildInfo)

$archivePath = Join-Path $out $archive
Compress-Archive -LiteralPath (Join-Path $out $folder) -DestinationPath $archivePath -Force
$hash = (Get-FileHash -LiteralPath $archivePath -Algorithm SHA256).Hash.ToLowerInvariant()
[System.IO.File]::WriteAllText((Join-Path $out 'SHA256SUMS'), "$hash  $archive`n")
[System.Console]::Out.WriteLine("Archive: $archivePath")
