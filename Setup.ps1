#requires -Version 5.1
[CmdletBinding(DefaultParameterSetName = 'Source')]
param(
    [string]$Root = $(if ($env:CIRNET_TOOLCHAINS_ROOT) { $env:CIRNET_TOOLCHAINS_ROOT } else { Join-Path $env:LOCALAPPDATA 'CIRNETLAB/Toolchains' }),
    [string]$ExistingRoot,
    [Parameter(Mandatory, ParameterSetName = 'Prebuilt')][string]$Prebuilt,
    [Parameter(Mandatory, ParameterSetName = 'Prebuilt')][ValidatePattern('^[a-fA-F0-9]{64}$')][string]$PrebuiltSha256,
    [Parameter(ParameterSetName = 'Source')][string]$Rustup,
    [Parameter(ParameterSetName = 'Source')][ValidatePattern('^[a-fA-F0-9]{64}$')][string]$RustupSha256,
    [Parameter(ParameterSetName = 'Source')][switch]$Offline,
    [switch]$StartService
)

$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT' -or !(Test-Path (Join-Path $env:SystemRoot 'System32'))) {
    throw 'Toolchains bootstrap requires Windows x64.'
}
if ([Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne 'X64') {
    throw 'Toolchains bootstrap requires Windows x64.'
}
foreach ($path in @($Root, $ExistingRoot)) {
    if ($path -and $path -notmatch '^[A-Za-z]:[\\/]') { throw 'Use absolute local drive paths.' }
}
$Root = [IO.Path]::GetFullPath($Root)
if (!$ExistingRoot) {
    $adjacent = Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) 'tools-environment'
    if (Test-Path -LiteralPath $adjacent -PathType Container) { $ExistingRoot = $adjacent }
}
$null = [IO.Directory]::CreateDirectory($Root)
$lock = [IO.File]::Open((Join-Path $Root 'bootstrap.lock'), [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
$msvcEnvironment = @{}
$oldRustup = $env:RUSTUP_HOME
$oldCargo = $env:CARGO_HOME
$oldTarget = $env:CARGO_TARGET_DIR
$oldBuild = $env:CARGO_BUILD_BUILD_DIR
$oldRoot = $env:CIRNET_TOOLCHAINS_ROOT
$oldPath = $env:PATH
$oldRustupAuto = $env:RUSTUP_AUTO_INSTALL
$env:RUSTUP_AUTO_INSTALL = '0'

function Assert-Hash([string]$File, [string]$Expected) {
    if (!(Test-Path -LiteralPath $File -PathType Leaf) -or (Get-FileHash -LiteralPath $File -Algorithm SHA256).Hash -ine $Expected) {
        throw "SHA-256 verification failed for $File."
    }
}

function Test-Rust([string]$Cargo, [string]$Channel) {
    if (!$Cargo -or !(Test-Path -LiteralPath $Cargo -PathType Leaf)) { return $false }
    $version = & $Cargo --version
    ($LASTEXITCODE -eq 0 -and [string]$version -match ('^cargo ' + [regex]::Escape($Channel) + '(?:\s|$)'))
}

try {
    if ($PSCmdlet.ParameterSetName -eq 'Prebuilt') {
        $source = (Resolve-Path -LiteralPath $Prebuilt).ProviderPath
        Assert-Hash $source $PrebuiltSha256
        $sha256 = $PrebuiltSha256.ToLowerInvariant()
    } else {
        $channel = [regex]::Match((Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot 'rust-toolchain.toml')),
            '(?m)^channel = "(\d+\.\d+\.\d+)"\r?$').Groups[1].Value
        if (!$channel) { throw 'The pinned Rust channel is missing.' }
        $rustHome = Join-Path $Root 'bootstrap/rustup'
        $cargoHome = Join-Path $Root 'bootstrap/cargo'
        $localCargo = Join-Path $rustHome "toolchains/$channel-x86_64-pc-windows-msvc/bin/cargo.exe"
        $cargo = Get-Command cargo.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        Push-Location -LiteralPath $PSScriptRoot
        try {
            if (Test-Rust $localCargo $channel) {
                $env:RUSTUP_HOME = $rustHome
                $env:CARGO_HOME = $cargoHome
                $cargoPath = $localCargo
            } elseif ($cargo -and (Test-Rust $cargo.Source $channel)) {
                $cargoPath = $cargo.Source
            } else {
                if ($Offline) { throw 'Use a verified prebuilt executable or an already provisioned Rust toolchain for offline bootstrap.' }
                if (!$Rustup -or !$RustupSha256) { throw 'Supply a reviewed rustup-init executable and SHA-256 or use a verified prebuilt executable.' }
                $rustupPath = (Resolve-Path -LiteralPath $Rustup).ProviderPath
                Assert-Hash $rustupPath $RustupSha256
                $env:RUSTUP_HOME = $rustHome
                $env:CARGO_HOME = $cargoHome
                & $rustupPath -y --no-modify-path --default-host x86_64-pc-windows-msvc --default-toolchain $channel --profile minimal
                if ($LASTEXITCODE -ne 0 -or !(Test-Rust $localCargo $channel)) { throw 'Rust provisioning failed.' }
                $cargoPath = $localCargo
            }

            if ($env:VSCMD_ARG_TGT_ARCH -ne 'x64') {
                $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
                if (!(Test-Path -LiteralPath $vswhere -PathType Leaf)) { throw 'Install the x64 MSVC Build Tools and Windows SDK or use a verified prebuilt executable.' }
                $vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
                if (!$vs) { throw 'An x64 MSVC Build Tools installation is required for source bootstrap.' }
                $dev = Join-Path $vs 'Common7/Tools/VsDevCmd.bat'
                $settings = & (Join-Path $env:SystemRoot 'System32/cmd.exe') /d /s /c ('""' + $dev + '" -arch=amd64 -host_arch=amd64 >nul && set"')
                if ($LASTEXITCODE -ne 0) { throw 'Could not initialize the MSVC build environment.' }
                foreach ($line in $settings) {
                    if ($line -match '^(PATH|INCLUDE|LIB|LIBPATH|VCToolsInstallDir|WindowsSdkDir|WindowsSDKVersion)=(.*)$') {
                        $msvcEnvironment[$Matches[1]] = [Environment]::GetEnvironmentVariable($Matches[1])
                        [Environment]::SetEnvironmentVariable($Matches[1], $Matches[2])
                    }
                }
            }

            $env:CARGO_TARGET_DIR = Join-Path $Root 'bootstrap/target'
            $env:CARGO_BUILD_BUILD_DIR = $env:CARGO_TARGET_DIR
            $env:PATH = ([IO.Path]::GetDirectoryName($cargoPath)) + [IO.Path]::PathSeparator + $env:PATH
            $argsForCargo = @('build', '--locked', '--release', '--bin', 'cirnet-toolchains')
            if ($Offline) { $argsForCargo += '--offline' }
            & $cargoPath @argsForCargo
            if ($LASTEXITCODE -ne 0) { throw "Toolchains build failed with exit code $LASTEXITCODE." }
            $source = Join-Path $env:CARGO_TARGET_DIR 'release/cirnet-toolchains.exe'
            $sha256 = (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash.ToLowerInvariant()
        } finally { Pop-Location }
    }

    $install = Join-Path $Root "clients/$sha256"
    $null = [IO.Directory]::CreateDirectory($install)
    $exe = Join-Path $install 'cirnet-toolchains.exe'
    if (!(Test-Path -LiteralPath $exe)) {
        $temporary = Join-Path $install ([guid]::NewGuid().ToString('N') + '.tmp')
        try {
            Copy-Item -LiteralPath $source -Destination $temporary
            Assert-Hash $temporary $sha256
            [IO.File]::Move($temporary, $exe)
        } finally {
            if (Test-Path -LiteralPath $temporary) { Remove-Item -LiteralPath $temporary }
        }
    }
    Assert-Hash $exe $sha256

    $config = Join-Path $Root 'config.json'
    if ($ExistingRoot -and !(Test-Path -LiteralPath $config)) {
        $temporary = Join-Path $Root ([guid]::NewGuid().ToString('N') + '.tmp')
        try {
            $json = @{ existing_root = [IO.Path]::GetFullPath($ExistingRoot) } | ConvertTo-Json
            [IO.File]::WriteAllText($temporary, $json)
            [IO.File]::Move($temporary, $config)
        } finally {
            if (Test-Path -LiteralPath $temporary) { Remove-Item -LiteralPath $temporary }
        }
    }

    $env:CIRNET_TOOLCHAINS_ROOT = $Root
    $service = $null
    if ($StartService) {
        $request = '{"version":1,"request":{"action":"status"}}'
        $service = ($request | & $exe request --start | ConvertFrom-Json)
        if ($LASTEXITCODE -ne 0 -or !$service.ok) { throw "Toolchains service start failed. $($service.error.message)" }
    }
    [pscustomobject]@{ executable = $exe; sha256 = $sha256; root = $Root; service = $service }
} finally {
    if ($msvcEnvironment) {
        foreach ($item in $msvcEnvironment.GetEnumerator()) { [Environment]::SetEnvironmentVariable($item.Key, $item.Value) }
    }
    $env:CIRNET_TOOLCHAINS_ROOT = $oldRoot
    $env:RUSTUP_HOME = $oldRustup
    $env:CARGO_HOME = $oldCargo
    $env:CARGO_TARGET_DIR = $oldTarget
    $env:CARGO_BUILD_BUILD_DIR = $oldBuild
    $env:PATH = $oldPath
    $env:RUSTUP_AUTO_INSTALL = $oldRustupAuto
    $lock.Dispose()
}
