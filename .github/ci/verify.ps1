#requires -Version 7.4
param(
    [Parameter(Mandatory)][ValidateSet('Host','Preflight','ExitProbe','Fetch','Checks','Build','Smoke')][string]$Stage,
    [string]$VerificationDesktop
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$entryDirectory = (Get-Location).Path
$root = (Resolve-Path "$PSScriptRoot/../..").Path
Set-Location -LiteralPath $root
$logs = if ($env:CI_LOGS) { $env:CI_LOGS } else { Join-Path $env:RUNNER_TEMP 'cirnet-ci-logs' }
New-Item -ItemType Directory -Force $logs | Out-Null

function Invoke-Logged([string]$Name, [string]$Program, [string[]]$Arguments) {
    & $Program @Arguments 2>&1 | Tee-Object -FilePath (Join-Path $logs "$Name.log")
    if ($LASTEXITCODE -ne 0) { throw "$Name exited with code $LASTEXITCODE." }
}

function Require([bool]$Condition, [string]$Message) {
    if (!$Condition) { throw $Message }
}

if ($IsWindows -and $Stage -in 'Preflight','ExitProbe','Checks','Smoke') {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = [Security.Principal.WindowsPrincipal]::new($identity)
    $admin = $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    if ($VerificationDesktop) {
        Add-Type -Path "$PSScriptRoot/WindowsStandardUser.cs"
        Require (!$admin -and ![CirnetStandardUser]::IsElevated($identity.AccessToken)) 'Windows verification child is elevated.'
        $desktop = [CirnetStandardUser]::CurrentDesktop()
        Require ($desktop -ceq $VerificationDesktop) "Windows verification attached to an unexpected desktop: $desktop."
        Require ($entryDirectory -ieq $root) "Windows verification started in the wrong directory: $entryDirectory."
        @('administrator=false','tokenElevated=false',"desktop=$desktop","workingDirectory=$entryDirectory") |
            Set-Content (Join-Path $logs "windows-$Stage-token.log")
    } elseif ($Stage -in 'Preflight','ExitProbe' -or $admin) {
        & "$PSScriptRoot/windows-standard-user.ps1" -Stage $Stage -Logs $logs
        return
    } else {
        'administrator=false' | Set-Content (Join-Path $logs "windows-$Stage-token.log")
    }
}

if ($Stage -eq 'ExitProbe') {
    Require ($IsWindows -and !!$VerificationDesktop) 'ExitProbe requires a Windows verification child.'
    exit 73
}

if ($Stage -eq 'Preflight') {
    Require ($IsWindows -and !!$VerificationDesktop) 'Preflight requires a Windows verification child.'
    $profile = $env:USERPROFILE
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $profile '.cargo' }
    $rustup = (Get-Command rustup -CommandType Application).Path
    $cargo = (Get-Command cargo -CommandType Application).Path
    $rustHome = Invoke-Logged 'preflight-rustup-home' $rustup @('show','home') | Select-Object -Last 1
    $rust = @(Invoke-Logged 'preflight-rustc' 'rustc' @('-vV'))
    Require ($rust -ccontains "host: $env:CI_TARGET") 'Preflight Rust host differs from the pinned target.'
    Invoke-Logged 'preflight-cargo' $cargo @('--version')
    foreach ($directory in $profile,$env:LOCALAPPDATA,$cargoHome,$rustHome) {
        Require ([IO.Path]::IsPathFullyQualified($directory) -and
            (Test-Path -LiteralPath $directory -PathType Container)) "Preflight cannot access directory: $directory."
    }

    $null = Get-Content -LiteralPath (Join-Path $root 'Cargo.lock') -TotalCount 1
    New-Item -ItemType Directory -Force $env:CARGO_TARGET_DIR | Out-Null
    foreach ($directory in @($env:CARGO_TARGET_DIR, [IO.Path]::GetTempPath())) {
        $probePath = Join-Path $directory ".cirnet-ci-$([guid]::NewGuid().ToString('N'))"
        $probe = [IO.FileStream]::new($probePath, [IO.FileMode]::CreateNew, [IO.FileAccess]::ReadWrite,
            [IO.FileShare]::None, 4096, [IO.FileOptions]::DeleteOnClose)
        try {
            $probe.WriteByte(73)
            $probe.Position = 0
            Require ($probe.ReadByte() -eq 73) "Preflight could not read back its probe in $directory."
        } finally { $probe.Dispose() }
    }
    [ordered]@{
        profile = $profile
        local_app_data = $env:LOCALAPPDATA
        path_entries = $env:PATH.Split(';').Count
        cargo = $cargo
        cargo_home = $cargoHome
        rustup = $rustup
        rustup_home = $rustHome
        target_dir = $env:CARGO_TARGET_DIR
        working_directory = $entryDirectory
        desktop = $VerificationDesktop
    } | ConvertTo-Json | Set-Content (Join-Path $logs 'windows-preflight-environment.json')
    return
}
if ($Stage -eq 'Host') {
    Require ([Runtime.InteropServices.RuntimeInformation]::OSArchitecture -eq 'X64' -and
        [Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture -eq 'X64') 'BLOCKED: a native x64 host and shell are required.'
    Require ($env:RUNNER_ENVIRONMENT -ceq 'github-hosted') 'BLOCKED: use an ephemeral GitHub-hosted runner.'
    $details = [ordered]@{
        target = $env:CI_TARGET
        image = $env:CI_IMAGE
        image_version = $env:ImageVersion
        runner_environment = $env:RUNNER_ENVIRONMENT
        kernel = [Environment]::OSVersion.VersionString
        powershell = $PSVersionTable.PSVersion.ToString()
    }
    if ($IsWindows) {
        Require ($env:CI_TARGET -ceq 'x86_64-pc-windows-msvc') 'BLOCKED: expected Windows x64 MSVC.'
        $os = Get-CimInstance Win32_OperatingSystem
        Require ($os.Caption -match 'Windows Server 2025' -and $os.BuildNumber -eq '26100') "BLOCKED: expected Windows Server 2025, found $($os.Caption) ($($os.BuildNumber))."
        $details.os = $os.Caption
        $details.build = $os.BuildNumber
        $principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
        $details.administrator = $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
        $vswhere = Join-Path ([Environment]::GetEnvironmentVariable('ProgramFiles(x86)')) 'Microsoft Visual Studio/Installer/vswhere.exe'
        $vs = Invoke-Logged 'vswhere' $vswhere @('-latest','-products','*','-requires',
            'Microsoft.VisualStudio.Component.VC.Tools.x86.x64','-property','installationPath') | Select-Object -Last 1
        Require (![string]::IsNullOrWhiteSpace($vs)) 'BLOCKED: Visual Studio x64 C++ tools are unavailable.'
        $msvc = Join-Path $vs 'VC/Tools/MSVC'
        $compiler = Get-ChildItem -Path "$msvc/*/bin/Hostx64/x64/cl.exe" -File | Select-Object -First 1
        Require ($null -ne $compiler -and (Test-Path (Join-Path $compiler.DirectoryName 'link.exe'))) 'BLOCKED: missing native MSVC compiler or linker.'
        $kit = (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots').KitsRoot10
        $sdk = @(Get-ChildItem (Join-Path $kit 'Lib') -Directory | Where-Object {
            (Test-Path "$($_.FullName)/um/x64/kernel32.lib") -and (Test-Path "$($_.FullName)/ucrt/x64/ucrt.lib") -and
                (Test-Path "$kit/Include/$($_.Name)/um/Windows.h")
        } | Sort-Object Name | Select-Object -ExpandProperty Name)
        Require ($sdk.Count -gt 0) 'BLOCKED: missing x64 Windows SDK headers or import libraries.'
        $details.msvc = $compiler.VersionInfo.FileVersion
        $details.windows_sdk = $sdk
    } else {
        Require ($IsLinux -and $env:CI_TARGET -ceq 'x86_64-unknown-linux-gnu') 'BLOCKED: expected native Linux x64.'
        $os = Get-Content /etc/os-release
        $os | Set-Content (Join-Path $logs 'os-release.log')
        Require (($os -contains 'ID=ubuntu') -and ($os -contains 'VERSION_ID="26.04"') -and
            (($os -join ' ') -match 'PRETTY_NAME="Ubuntu [^"]* LTS"')) 'BLOCKED: Ubuntu 26.04 LTS is required.'
        Require ((& uname -m) -ceq 'x86_64' -and (& uname -r) -notmatch '(?i)microsoft|wsl') 'BLOCKED: native Ubuntu x86_64 is required.'
        & systemd-detect-virt --container
        Require ($LASTEXITCODE -eq 1) 'BLOCKED: a native hosted VM is required, outside containers.'
        $uid = & id -u
        $caps = (Select-String -LiteralPath /proc/self/status -Pattern '^CapEff:\s+0+$')
        Require ($uid -match '^[1-9][0-9]*$' -and $null -ne $caps) 'BLOCKED: Linux verification requires a non-root process without effective capabilities.'
        $details.os = ($os | Where-Object { $_ -clike 'PRETTY_NAME=*' })
        $details.uid = [int]$uid
        $details.effective_capabilities = 0
        $details.compiler = (Invoke-Logged 'cc' '/usr/bin/cc' @('--version') | Select-Object -First 1)
    }
    $details | ConvertTo-Json -Depth 5 | Set-Content (Join-Path $logs 'environment.json')
    $channel = [regex]::Match((Get-Content rust-toolchain.toml -Raw), '(?m)^channel = "([0-9.]+)"\r?$').Groups[1].Value
    Require ($channel -ne '') 'rust-toolchain.toml must select an exact Rust release.'
    Invoke-Logged 'rustup' 'rustup' @('toolchain','install',"$channel-$env:CI_TARGET",'--profile','minimal','--component','rustfmt,clippy')
    $rust = @(Invoke-Logged 'rustc' 'rustc' @('-vV'))
    Require ($rust -ccontains "host: $env:CI_TARGET" -and $rust -ccontains "release: $channel") 'Rust host or release differs from the reviewed target.'
    if ($IsWindows) {
        & "$PSScriptRoot/windows-standard-user.ps1" -Stage Preflight -Logs $logs
        & "$PSScriptRoot/windows-standard-user.ps1" -Stage ExitProbe -Logs $logs
    }
    $details.rustc = $rust
    $details.cargo = (Invoke-Logged 'cargo-version' 'cargo' @('--version'))
    $details.git = (Invoke-Logged 'git-version' 'git' @('--version'))
    $python = if ($IsWindows) { 'python' } else { 'python3' }
    $details.python = (Invoke-Logged 'python-version' $python @('--version'))
    $details | ConvertTo-Json -Depth 5 | Set-Content (Join-Path $logs 'environment.json')
    $identity = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData(
        [Text.Encoding]::UTF8.GetBytes(($details | ConvertTo-Json -Compress -Depth 5)))).ToLowerInvariant()
    "identity=$identity" | Add-Content $env:GITHUB_OUTPUT
    "SOURCE_DATE_EPOCH=$(& git log -1 --format=%ct)" | Add-Content $env:GITHUB_ENV
    "CARGO_ENCODED_RUSTFLAGS=--remap-path-prefix=$root=/cirnet/source" | Add-Content $env:GITHUB_ENV
    return
}

$cli = if ($env:CI_CLI_ROOT) { $env:CI_CLI_ROOT } else { Join-Path $root 'target/consumers/cli' }
$testing = if ($env:CI_TESTING_ROOT) { $env:CI_TESTING_ROOT } else { Join-Path $root 'target/consumers/testing' }
$cliManifest = Join-Path $cli 'Cargo.toml'
switch ($Stage) {
    'Fetch' {
        foreach ($input in @(@($root, $env:CIRNET_TOOLCHAINS_BUILD_REVISION), @($cli, $env:CLI_REVISION), @($testing, $env:TESTING_REVISION))) {
            $revision = & git -C $input[0] rev-parse HEAD
            Require ($LASTEXITCODE -eq 0 -and $revision -ceq $input[1]) "Checkout does not match pinned revision $($input[1])."
        }
        Invoke-Logged 'fetch-toolchains' 'cargo' @('fetch','--locked','--target',$env:CI_TARGET)
        Invoke-Logged 'fetch-cli' 'cargo' @('fetch','--locked','--target',$env:CI_TARGET,'--manifest-path',$cliManifest)
    }
    'Checks' {
        Invoke-Logged 'fmt' 'cargo' @('fmt','--all','--','--check')
        Invoke-Logged 'clippy' 'cargo' @('clippy','--locked','--offline','--all-targets','--all-features','--','-D','warnings')
        Invoke-Logged 'tests' 'cargo' @('test','--locked','--offline','--all-features')
        $summary = Get-Content (Join-Path $logs 'tests.log') -Raw
        $nativeTest = if ($IsWindows) { 'provider_timeout_cancellation_and_exit_reap_the_process_tree' }
            else { 'provider_control_loss_reaps_a_detached_descendant' }
        Require ($summary -match "(?m)^test [^\r\n]*$nativeTest \.\.\. ok" -and
            $summary -notmatch '\b[1-9][0-9]* ignored\b') 'A mandatory native test was not run, or a test was ignored.'
    }
    'Build' {
        Invoke-Logged 'release-toolchains' 'cargo' @('build','--locked','--offline','--release')
        Invoke-Logged 'release-cli' 'cargo' @('build','--locked','--offline','--release','--manifest-path',$cliManifest)
    }
    'Smoke' {
        & "$PSScriptRoot/smoke.ps1" -Testing $testing -Logs $logs
    }
}
