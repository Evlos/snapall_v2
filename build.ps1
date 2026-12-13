# Builds the release version and puts it into bin\x64\Release.
#
# The original C++ app has two build paths (MSBuild and build.ps1); the Rust
# app needs only one, but it should be reproducible: this script is the one
# that produces the artefact that is shipped.

$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $MyInvocation.MyCommand.Path
Push-Location $root

try {
    # Cargo is not always on the PATH of a fresh shell.
    $cargo = Get-Command cargo -ErrorAction SilentlyContinue
    if (-not $cargo) {
        $candidate = Join-Path $env:USERPROFILE ".cargo\bin\cargo.exe"
        if (Test-Path $candidate) {
            $cargo = $candidate
        }
        else {
            throw "cargo was not found; install Rust from https://rustup.rs"
        }
    }

    Write-Host "== cargo build --release"
    & $cargo build --release
    if ($LASTEXITCODE -ne 0) {
        throw "the build failed"
    }

    $built = "target\release\snapall_v2.exe"
    if (-not (Test-Path $built)) {
        throw "$built was not built"
    }

    $destination = "bin\x64\Release"
    New-Item -ItemType Directory -Force -Path $destination | Out-Null
    Copy-Item $built "$destination\snapall_v2.exe" -Force

    $size = (Get-Item "$destination\snapall_v2.exe").Length
    $hash = (Get-FileHash "$destination\snapall_v2.exe" -Algorithm SHA256).Hash

    Write-Host ""
    Write-Host "== done"
    Write-Host "   $destination\snapall_v2.exe"
    Write-Host "   $size bytes"
    Write-Host "   sha256 $hash"
}
finally {
    Pop-Location
}
