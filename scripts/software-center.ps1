# Builds the Software Center for a release, for Windows, into
# scripts/release/software-center: a .zip with the program. GPUI compiles its
# shaders with fxc.exe, which only runs on Windows, so unlike zoi.exe this is
# not built on Linux.

$ErrorActionPreference = "Stop"
$PSNativeCommandUseErrorActionPreference = $true

$target = "x86_64-pc-windows-msvc"
$name = "zoi-software-center"
$output = Join-Path $PWD "scripts/release/software-center"

function Invoke-Checked {
    param([string]$Program, [string[]]$Arguments)
    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$Program $($Arguments -join ' ') failed with exit code $LASTEXITCODE"
    }
}

$env:ZOI_COMMIT_HASH = (git rev-parse --short=10 HEAD)
$env:RUSTFLAGS = "-C target-feature=+crt-static"

Invoke-Checked "rustup" @("target", "add", $target)
Invoke-Checked "cargo" @("build", "-p", $name, "--target", $target, "--release")

New-Item -ItemType Directory -Force -Path $output | Out-Null
$archive = Join-Path $output "$name-windows-amd64.zip"
Compress-Archive -Force -Path "target/$target/release/$name.exe" -DestinationPath $archive
Write-Host "Built $archive"
