# Builds the Media Writer for Windows and starts it, for CI's trial jobs. When
# it does not start, this says why. GPUI compiles its shaders with fxc.exe,
# which only runs on Windows.
#
#   media-writer-trial.ps1 prepare|build|trim TARGET

param(
    [Parameter(Mandatory)][ValidateSet("prepare", "build", "trim")]
    [string]$Step,
    [Parameter(Mandatory)][string]$Target
)

$ErrorActionPreference = "Stop"
# Downloads are slow with a progress bar.
$ProgressPreference = "SilentlyContinue"

$llvm = "C:\Program Files\LLVM\bin"
$exe = "target\$Target\debug\zoios-media-writer.exe"

function Invoke-Checked {
    param([string]$Program, [string[]]$Arguments)
    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$Program $($Arguments -join ' ') failed with exit code $LASTEXITCODE"
    }
}

# Cargo finds the compiler, nmake and the libraries for ARM64 by itself, once
# they are there: the runner's Visual Studio comes without them.
function Install-Arm64Tools {
    $component = "Microsoft.VisualStudio.Component.VC.Tools.ARM64"
    $installer = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer"
    $find = @("-latest", "-products", "*", "-property", "installationPath")
    $with = & "$installer\vswhere.exe" @find -requires $component
    if ($with) {
        Write-Host "The ARM64 tools are in $with"
        return
    }
    $path = & "$installer\vswhere.exe" @find
    if (-not $path) { throw "there is no Visual Studio" }
    Write-Host "Adding the ARM64 tools to $path"
    $arguments = "modify --installPath `"$path`" --add $component " +
        "--quiet --norestart --nocache"
    $process = Start-Process "$installer\setup.exe" $arguments -Wait -PassThru
    # 3010: it is done, but wants a restart.
    if ($process.ExitCode -notin 0, 3010) {
        throw "Visual Studio's installer ended with $($process.ExitCode)"
    }
    # Better now than after half an hour of building.
    if (-not (& "$installer\vswhere.exe" @find -requires $component)) {
        throw "the ARM64 tools are still missing"
    }
}

# CI gives every job all its variables. A trial build has no business seeing
# the keys that releases are signed with, and Windows starts no process with
# more than 64 KiB of variables. Only names are shown, never what is in them.
function Remove-Secrets {
    $secret = "KEY|TOKEN|SECRET|PASS|PRIVATE|CREDENTIAL|CERT|SIGN|_B32$|AUTH"
    # The address has a token in it; the others can be long.
    $other = "^CI_REPOSITORY_URL$|^GITLAB_FEATURES$|^CI_.*(MESSAGE|DESCRIPTION)$"
    foreach ($variable in Get-ChildItem Env:) {
        $name = $variable.Name
        $long = $variable.Value.Length -gt 4096 -and
            $name -notin "Path", "PSModulePath"
        if ($name -match $secret -or $name -match $other -or $long) {
            Remove-Item -LiteralPath "Env:$name"
            Write-Host "Without the variable $name"
        }
    }
}

# What GPUI and the other crates are linked with. Every Windows 10 (from
# version 1703 on) and Windows 11 has all of it; a Windows Server without a
# desktop does not.
$desktop = @(
    "comctl32.dll", "d3d11.dll", "dcomp.dll", "dwmapi.dll", "dwrite.dll",
    "dxgi.dll", "gdiplus.dll", "icuuc.dll", "imm32.dll",
    "uiautomationcore.dll", "winmm.dll")

# The libraries that the program or library $Path needs to start. What is
# loaded only when it is used is left out.
function Get-Imports {
    param([string]$Path)
    $delayed = $false
    foreach ($line in & "$llvm\llvm-readobj.exe" --coff-imports $Path) {
        if ($line -match '^\s*(Delay)?Import \{') {
            $delayed = $line -match 'Delay'
        } elseif (-not $delayed -and $line -match '^\s*Name: (\S+)') {
            $Matches[1].ToLower()
        }
    }
}

# Shows which libraries this Windows does not have, also those that only its
# own libraries need. Returns the imports of the program $Path that lead there.
function Find-Missing {
    param([string]$Path)
    $seen = @{}
    $bad = @{}
    $queue = New-Object System.Collections.Queue
    foreach ($name in Get-Imports $Path) {
        Write-Host "library: $name"
        $queue.Enqueue(@($name, $name, "the program"))
    }
    while ($queue.Count -gt 0) {
        $name, $first, $by = $queue.Dequeue()
        # Names that stand for whatever has the function are no files.
        if ($name -match '^(api|ext)-ms-') { continue }
        $file = "$env:SystemRoot\System32\$name"
        if (-not (Test-Path $file)) {
            Write-Host "MISSING LIBRARY: $name, needed by $by"
            $bad[$first] = $true
            continue
        }
        if ($seen[$name]) { continue }
        $seen[$name] = $true
        foreach ($next in Get-Imports $file) {
            if (-not $seen[$next]) { $queue.Enqueue(@($next, $first, $name)) }
        }
    }
    $bad.Keys | Sort-Object
}

# Starts the program $Path, and returns its exit code as Windows writes them.
function Start-Program {
    param([string]$Path)
    & $Path --version | Out-Host
    "0x{0:X8}" -f $LASTEXITCODE
}

# Starts a copy of the program $Path that surely has a manifest. Without one,
# a function of the common controls is missing (0xC0000139).
function Start-WithManifest {
    param([string]$Path)
    $mt = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\mt.exe" |
        Select-Object -Last 1
    if (-not $mt) {
        Write-Host "There is no mt.exe"
        return
    }
    $copy = $Path -replace '\.exe$', '-manifest.exe'
    Copy-Item -Force $Path $copy
    & $mt.FullName -nologo -manifest crates\software-center\data\windows.manifest `
        "-outputresource:$copy;#1" | Out-Host
    Write-Host "With the manifest of the Software Center it ends with $(Start-Program $copy)"
}

# Says why the program did not start. If that is only because this Windows has
# no desktop, starts it without what is missing; else this is an error.
function Test-WithoutDesktop {
    param([string]$Code)
    $windows = Get-ItemProperty "HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion"
    $kind = $windows.InstallationType
    Write-Host "--- This is $($windows.ProductName), $kind, build $($windows.CurrentBuild)"

    Write-Host "--- What it is linked with"
    $missing = @(Find-Missing $exe)

    Write-Host "--- Its resources"
    & "$llvm\llvm-readobj.exe" --coff-resources $exe |
        Select-String "Type:|Name:" | Out-Host

    Write-Host "--- With a manifest"
    Start-WithManifest ".\$exe"

    if ($Code -ne "0xC0000135" -or $missing.Count -eq 0) {
        throw "the program does not start: $Code"
    }
    $unknown = @($missing | Where-Object { $_ -notin $desktop })
    if ($kind -ne "Server Core" -or $unknown.Count -gt 0) {
        throw "the program does not start here: no $($missing -join ', ')"
    }

    Write-Host "--- Without $($missing -join ', ') until it is used"
    $link = @("-C", "link-arg=delayimp.lib")
    foreach ($name in $missing) { $link += "-C", "link-arg=/DELAYLOAD:$name" }
    Invoke-Checked "cargo" (@(
        "rustc", "--config", ".config/media-writer-trial.toml",
        "-p", "zoios-media-writer", "--bin", "zoios-media-writer",
        "--target", $Target, "--") + $link)
    $second = Start-Program ".\$exe"
    Write-Host "It ends with $second"
    if ($second -ne "0x00000000") {
        Find-Missing $exe | Out-Null
        Start-WithManifest ".\$exe"
        throw "the program does not start, also without them: $second"
    }
    Write-Host ("The program starts. As it is released it does not start on " +
        "this Windows Server without a desktop, which has no " +
        "$($missing -join ', '). Windows 10 and 11 have them.")
}

Remove-Secrets

switch ($Step) {
    "prepare" {
        # The virus scanner reads every file the compiler writes. The machine
        # is thrown away after the job.
        try {
            Add-MpPreference -ExclusionPath $PWD, "$env:USERPROFILE\.rustup"
        } catch {
            Write-Host "The virus scanner stays on: $_"
        }
        if ($Target -like "aarch64-*") { Install-Arm64Tools }
        # Perl and NASM build OpenSSL and aws-lc. OpenSSL's bindings are
        # generated with libclang.
        Invoke-Checked "choco" @(
            "install", "strawberryperl", "nasm", "llvm", "-y", "--no-progress")
        Invoke-WebRequest -UseBasicParsing https://win.rustup.rs/x86_64 `
            -OutFile rustup-init.exe
        Invoke-Checked ".\rustup-init.exe" @(
            "-y", "--profile", "minimal", "--target", $Target)
    }
    "build" {
        $env:LIBCLANG_PATH = $llvm
        $env:Path = "C:\Strawberry\perl\bin;C:\Program Files\NASM;$llvm;" +
            "$env:USERPROFILE\.cargo\bin;$env:Path"
        # Only what is in the project's folder can be kept for the next job.
        $env:CARGO_HOME = "$PWD\.cargo"
        $env:RUSTFLAGS = "-C target-feature=+crt-static"
        Invoke-Checked "cargo" @(
            "build", "--config", ".config/media-writer-trial.toml",
            "-p", "zoios-media-writer", "--target", $Target)
        if ($Target -notlike "x86_64-*") {
            Write-Host "A program for another processor cannot be started here."
            return
        }
        $code = Start-Program ".\$exe"
        Write-Host "It ends with $code"
        if ($code -ne "0x00000000") { Test-WithoutDesktop $code }
    }
    "trim" {
        # As .trim_target in .gitlab-ci.yml: Zoi's own crates are built again
        # each time, and what became too large starts again.
        foreach ($folder in "target\debug", "target\$Target\debug") {
            if (-not (Test-Path "$folder\build")) { continue }
            Remove-Item -Recurse -Force "$folder\build\zoi*"
            Get-ChildItem -File $folder | Where-Object Name -ne ".cargo-lock" |
                Remove-Item -Force
        }
        if (Test-Path target) {
            $size = (Get-ChildItem -Recurse -File target |
                Measure-Object Length -Sum).Sum / 1048576
            Write-Host "target\ without Zoi's own crates: $([int]$size) MiB"
            if ($size -gt 6144) { Remove-Item -Recurse -Force target }
        }
    }
}
