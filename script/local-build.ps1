<#
.SYNOPSIS
Builds a Windows release of Zed for manual use.

.DESCRIPTION
Uses an existing MSVC and Windows SDK environment or initializes one from
an installed Visual Studio toolchain. A portable toolchain can be configured
in the current shell using PATH, INCLUDE, and LIB. The pinned Rust toolchain,
CMake, and Git must already be available.

.PARAMETER Native
Optimizes Rust code for the current machine's CPU. Use this for a local build
that will run on this machine or a CPU with the same instruction set.

.PARAMETER ToolPath
Additional directories to put on PATH for this build only, in search order.

.PARAMETER CargoHome
Uses this Cargo home and its bin directory for the build.

.PARAMETER RustupHome
Uses this Rustup home for the build.
#>
[CmdletBinding()]
param(
    [switch]$Native,
    [string[]]$ToolPath = @(),
    [string]$CargoHome,
    [string]$RustupHome
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) {
    throw 'This script builds Zed on Windows.'
}

$target = switch ([System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture) {
    'X64' { 'x86_64-pc-windows-msvc' }
    'Arm64' { 'aarch64-pc-windows-msvc' }
    default { throw 'Zed requires x64 or ARM64 Windows.' }
}

$previousEnvironment = [Environment]::GetEnvironmentVariables('Process')

try {
    if ($CargoHome) {
        $env:CARGO_HOME = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($CargoHome)
    }
    if ($RustupHome) {
        $env:RUSTUP_HOME = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($RustupHome)
    }

    $toolDirectories = foreach ($directory in $ToolPath) {
        if (-not (Test-Path -LiteralPath $directory -PathType Container)) {
            throw "Tool directory does not exist [$directory]."
        }
        (Resolve-Path -LiteralPath $directory).ProviderPath
    }
    $cargoBin = if ($env:CARGO_HOME) { Join-Path $env:CARGO_HOME 'bin' } else { Join-Path $env:USERPROFILE '.cargo/bin' }
    $env:PATH = (@($toolDirectories | Where-Object { $_ }) + @($cargoBin, $env:PATH)) -join [IO.Path]::PathSeparator

    if (-not $env:INCLUDE -or -not $env:LIB -or
        -not (Get-Command cl.exe -CommandType Application -ErrorAction SilentlyContinue)) {
        $vswhere = Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'Microsoft Visual Studio/Installer/vswhere.exe'
        if (Test-Path -LiteralPath $vswhere -PathType Leaf) {
            $architecture, $component = if ($target -like 'aarch64-*') {
                'arm64', 'Microsoft.VisualStudio.Component.VC.Tools.ARM64'
            } else {
                'amd64', 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64'
            }
            $installation = & $vswhere -latest -products '*' -requires $component -property installationPath
            if ($LASTEXITCODE -ne 0) {
                throw 'vswhere failed while looking for an installed MSVC toolchain.'
            }
            if ($installation) {
                $developerShell = Join-Path $installation 'Common7/Tools/Launch-VsDevShell.ps1'
                $null = & $developerShell -Arch $architecture -HostArch $architecture -SkipAutomaticLocation
            }
        }
    }

    if ($env:VSINSTALLDIR -and -not (Get-Command cmake.exe -CommandType Application -ErrorAction SilentlyContinue)) {
        $cmakeDirectory = Join-Path $env:VSINSTALLDIR 'Common7/IDE/CommonExtensions/Microsoft/CMake/CMake/bin'
        if (Test-Path -LiteralPath (Join-Path $cmakeDirectory 'cmake.exe') -PathType Leaf) {
            $env:PATH = $cmakeDirectory + [IO.Path]::PathSeparator + $env:PATH
        }
    }

    foreach ($tool in @('rustup.exe', 'git.exe', 'cl.exe', 'link.exe', 'cmake.exe')) {
        if (-not (Get-Command $tool -CommandType Application -ErrorAction SilentlyContinue)) {
            throw "$tool is missing from PATH. Open an MSVC developer shell or configure the installed tools."
        }
    }

    if (-not $env:INCLUDE -or -not $env:LIB) {
        throw 'Set INCLUDE and LIB for the MSVC and Windows SDK environment before building.'
    }

    if ($env:ZED_RC_TOOLKIT_PATH) {
        $resourceCompiler = Join-Path $env:ZED_RC_TOOLKIT_PATH 'rc.exe'
        if (-not (Test-Path -LiteralPath $resourceCompiler -PathType Leaf)) {
            throw "Windows resource compiler was not found at [$resourceCompiler]."
        }
        $env:ZED_RC_TOOLKIT_PATH = (Resolve-Path -LiteralPath $env:ZED_RC_TOOLKIT_PATH).ProviderPath
    } else {
        $resourceCompiler = Get-Command rc.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if (-not $resourceCompiler) {
            throw 'Add the Windows SDK resource compiler to PATH or set ZED_RC_TOOLKIT_PATH.'
        }
        $env:ZED_RC_TOOLKIT_PATH = Split-Path -Parent $resourceCompiler.Source
    }

    foreach ($name in @('RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS')) {
        if (Test-Path -LiteralPath "Env:$name") {
            throw "Clear $name before building so Cargo uses the repository's required rustflags."
        }
    }

    Push-Location -LiteralPath (Split-Path -Parent $PSScriptRoot)
    try {
        $toolchainConfig = Get-Content -Raw -LiteralPath 'rust-toolchain.toml'
        $pin = [regex]::Match($toolchainConfig, '(?m)^channel\s*=\s*"([^"]+)"')
        if (-not $pin.Success) {
            throw 'Could not read the pinned Rust channel in rust-toolchain.toml.'
        }
        $toolchain = "$($pin.Groups[1].Value)-$target"

        $channel = (Get-Content -Raw -LiteralPath 'crates/zed/RELEASE_CHANNEL').Trim()
        if ($channel -cnotin @('dev', 'nightly', 'preview', 'stable')) {
            throw "Invalid release channel [$channel]."
        }

        $env:RELEASE_CHANNEL = $channel
        $env:ZED_RELEASE_CHANNEL = $channel
        $env:ZED_UPDATE_EXPLANATION = 'This local build is updated by rebuilding it from source.'

        $rustup = (Get-Command rustup.exe -CommandType Application | Select-Object -First 1).Source
        $metadataJson = & $rustup run $toolchain cargo metadata --format-version 1 --no-deps --offline --locked
        if ($LASTEXITCODE -ne 0) {
            throw "Cargo metadata failed. Check that the pinned Rust toolchain [$toolchain] is installed."
        }
        $metadata = $metadataJson | ConvertFrom-Json
        $zed = $metadata.packages | Where-Object { $_.name -eq 'zed' }
        $executable = Join-Path $metadata.target_directory "$target/release/zed.exe"

        $cargoArguments = @('build', '--locked', '--release', '--package', 'zed', '--bin', 'zed', '--target', $target)
        if ($Native) {
            # Cargo merges target rustflags arrays. RUSTFLAGS would override the required cfgs.
            $cargoArguments += @('--config', "target.'cfg(all())'.rustflags=['-C','target-cpu=native']")
        }

        Write-Host "Building Zed $($zed.version) ($channel) for $target."
        & $rustup run $toolchain cargo @cargoArguments
        if ($LASTEXITCODE -ne 0) {
            throw "Cargo build failed with exit code $LASTEXITCODE."
        }
        if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) {
            throw "Cargo finished without producing [$executable]."
        }

        Write-Output $executable
    } finally {
        Pop-Location
    }
} finally {
    $currentEnvironment = [Environment]::GetEnvironmentVariables('Process')
    foreach ($name in $currentEnvironment.Keys) {
        if (-not $previousEnvironment.Contains($name)) {
            [Environment]::SetEnvironmentVariable($name, $null, 'Process')
        }
    }
    foreach ($name in $previousEnvironment.Keys) {
        if ($currentEnvironment[$name] -cne $previousEnvironment[$name]) {
            [Environment]::SetEnvironmentVariable($name, $previousEnvironment[$name], 'Process')
        }
    }
}
