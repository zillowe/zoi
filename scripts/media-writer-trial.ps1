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

# Everything the program is linked with that this Windows does not have.
function Show-MissingImports {
    Add-Type -Namespace Trial -Name Loader -MemberDefinition @'
[DllImport("kernel32", CharSet = CharSet.Unicode, SetLastError = true)]
public static extern IntPtr LoadLibraryExW(string name, IntPtr file, uint flags);
[DllImport("kernel32", CharSet = CharSet.Ansi, ExactSpelling = true)]
public static extern IntPtr GetProcAddress(IntPtr library, string name);
'@
    $library = [IntPtr]::Zero
    $name = ""
    foreach ($line in & "$llvm\llvm-readobj.exe" --coff-imports $exe) {
        if ($line -match '^\s*Name: (\S+)') {
            $name = $Matches[1]
            # Only from System32.
            $library = [Trial.Loader]::LoadLibraryExW($name, [IntPtr]::Zero, 0x800)
            if ($library -eq [IntPtr]::Zero) {
                Write-Host "MISSING LIBRARY: $name"
            } else {
                Write-Host "library: $name"
            }
        } elseif ($line -match '^\s*Symbol: (\S+) \(' -and
            $library -ne [IntPtr]::Zero) {
            $function = $Matches[1]
            $address = [Trial.Loader]::GetProcAddress($library, $function)
            if ($address -eq [IntPtr]::Zero) {
                Write-Host "MISSING FUNCTION: $function in $name"
            }
        }
    }
}

# Starts the program $Path, and returns its exit code as Windows writes them.
function Start-Program {
    param([string]$Path)
    & $Path --version | Out-Host
    "0x{0:X8}" -f $LASTEXITCODE
}

function Show-WhyNot {
    $since = (Get-Date).AddMinutes(-5)
    Write-Host "--- What Windows wrote down"
    Get-WinEvent -FilterHashtable @{ LogName = "Application"; StartTime = $since } `
        -ErrorAction SilentlyContinue |
        Where-Object { $_.ProviderName -match "SideBySide|Application Error|Windows Error" } |
        ForEach-Object { Write-Host "$($_.ProviderName): $($_.Message)" }

    # TaskDialogIndirect is always missing here: it is in version 6 of the
    # common controls, which a program only gets when its manifest asks.
    Write-Host "--- What it is linked with"
    Show-MissingImports

    Write-Host "--- Its resources"
    & "$llvm\llvm-readobj.exe" --coff-resources $exe |
        Select-String "Type:|Name:" | Out-Host

    Write-Host "--- With the manifest of the Software Center"
    $mt = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\mt.exe" |
        Select-Object -Last 1
    if (-not $mt) {
        Write-Host "There is no mt.exe"
        return
    }
    $copy = $exe -replace '\.exe$', '-manifest.exe'
    Copy-Item $exe $copy
    & $mt.FullName -nologo -manifest crates\software-center\data\windows.manifest `
        "-outputresource:$copy;#1" | Out-Host
    Write-Host "It ends with $(Start-Program ".\$copy")"
}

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
        if ($code -ne "0x00000000") {
            Show-WhyNot
            throw "the program does not start: $code"
        }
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
