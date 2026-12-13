# Reproducible x64 MSVC build with repository-local dependencies and artifacts.
[CmdletBinding()]
param([switch]$Offline,[switch]$SkipTests)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$oldHome = $env:CARGO_HOME
$oldPath = $env:Path
Push-Location -LiteralPath $root
try {
    $env:CARGO_HOME = Join-Path $root '.cargo-local'
    if (-not (Get-Command cargo.exe -ErrorAction SilentlyContinue)) {
        $env:Path = (Join-Path $HOME '.cargo\bin') + ';' + $env:Path
    }
    if (-not (Get-Command cargo.exe -ErrorAction SilentlyContinue)) {
        throw 'Install Rust stable for x86_64-pc-windows-msvc with rustup.'
    }
    $flags = @('--locked')
    if ($Offline) { $flags += '--offline' }
    if (-not $SkipTests) {
        cargo.exe test @flags
        if ($LASTEXITCODE -ne 0) { throw 'Tests failed.' }
    }
    cargo.exe build --release @flags
    if ($LASTEXITCODE -ne 0) { throw 'Release build failed.' }
    $source = Join-Path $root 'target\release\ShakeCursor.exe'
    if ((Get-Item -LiteralPath $source).Length -gt 2MB) { throw 'Release executable exceeds 2 MiB.' }
    $dir = Join-Path $root 'dist'
    [void](New-Item -ItemType Directory -Force -Path $dir)
    $dest = Join-Path $dir 'ShakeCursor.exe'
    Copy-Item -LiteralPath $source -Destination $dest -Force
    $hash = (Get-FileHash -LiteralPath $dest -Algorithm SHA256).Hash
    if ($hash -ne (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash) {throw 'Copy verification failed.'}
    "Release: $dest"
    "Bytes: $((Get-Item -LiteralPath $dest).Length)"
    "SHA256: $hash"
} finally {
    $env:CARGO_HOME = $oldHome
    $env:Path = $oldPath
    Pop-Location
}
