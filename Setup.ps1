#requires -Version 5.1
[CmdletBinding(DefaultParameterSetName = 'Source')]
param(
    [string]$Root = $(if ($env:CIRNET_TOOLCHAINS_ROOT) { $env:CIRNET_TOOLCHAINS_ROOT } else { Join-Path $env:LOCALAPPDATA 'CIRNETLAB/Toolchains' }),
    [string]$ExistingRoot,
    [string]$ManagedRoot,
    [string]$DevelopmentRoot,
    [string]$TestingRoot,
    [switch]$Auto,
    [Parameter(DontShow)][switch]$AutoBootstrap,
    [switch]$Workspace,
    [string]$WorkspaceRoot = (Split-Path -Parent $PSScriptRoot),
    [switch]$PreviewOnly,
    [ValidatePattern('^[a-f0-9]{64}$')][string]$PreviewId,
    [ValidatePattern('^[a-f0-9]{40}$')][string]$SourceRevision,
    [switch]$AddToUserPath,
    [string[]]$Repository,
    [string[]]$AdditionalTool,
    [Parameter(ParameterSetName = 'Source')][switch]$BuildFromSource,
    [Parameter(ParameterSetName = 'Prebuilt')][string]$PrebuiltVersion,
    [Parameter(Mandatory, ParameterSetName = 'Prebuilt')][string]$Prebuilt,
    [Parameter(Mandatory, ParameterSetName = 'Prebuilt')][ValidatePattern('^[a-fA-F0-9]{64}$')][string]$PrebuiltSha256,
    [string]$Rustup,
    [ValidatePattern('^[a-fA-F0-9]{64}$')][string]$RustupSha256,
    [switch]$Offline,
    [switch]$StartService
)

$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT' -or !(Test-Path (Join-Path $env:SystemRoot 'System32'))) {
    throw 'Toolchains bootstrap requires Windows x64.'
}
if ([Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne 'X64') {
    throw 'Toolchains bootstrap requires Windows x64.'
}
if ($AddToUserPath -and ($Workspace -or @($Repository).Count -ne 1 -or $PreviewOnly)) {
    throw 'User PATH integration requires exactly one ready repository and an explicit -AddToUserPath.'
}
foreach ($path in @($Root, $ExistingRoot, $ManagedRoot, $DevelopmentRoot, $TestingRoot)) {
    if ($path -and $path -notmatch '^[A-Za-z]:[\\/]') { throw 'Use absolute local drive paths.' }
}
$Root = [IO.Path]::GetFullPath($Root)
if ($Auto) {
    if ($Workspace -or $AddToUserPath -or $AdditionalTool -or $StartService) {
        throw 'Use -Auto with workspace selection, bootstrap, preview or reviewed submission options.'
    }
    if ($PreviewOnly -and ($PreviewId -or $Prebuilt -or $BuildFromSource -or $TestingRoot -or $ExistingRoot -or $DevelopmentRoot -or $ManagedRoot)) {
        throw 'Auto preview uses the existing client and storage. Initialize explicitly to change them.'
    }
    $options = @('workspace-setup', '--anchor', $PSScriptRoot)
    if ($PSBoundParameters.ContainsKey('WorkspaceRoot')) { $options += @('--workspace-root', $WorkspaceRoot) }
    foreach ($checkout in $Repository) { $options += @('--repository', $checkout) }
    if ($Offline) { $options += '--offline' }
    if ($PreviewId) { $options += @('--preview-id', $PreviewId) }
    if ($PreviewOnly) {
        $options += '--preview'
    } else {
        $bootstrap = @{AutoBootstrap=$true}
        foreach ($key in 'Root','SourceRevision','BuildFromSource','Prebuilt','PrebuiltSha256','PrebuiltVersion','Rustup','RustupSha256','Offline') {
            if ($PSBoundParameters.ContainsKey($key)) { $bootstrap[$key] = $PSBoundParameters[$key] }
        }
        try { $null = & $PSCommandPath @bootstrap }
        catch {
            if ($Prebuilt -or $BuildFromSource -or $_.Exception.Message -notmatch 'does not match the selected source|SHA-256 verification failed|lacks the bootstrap identity') { throw }
            $bootstrap.BuildFromSource = $true
            $null = & $PSCommandPath @bootstrap
        }
        $options += '--configure'
        if ($TestingRoot) { $options += @('--testing-root', $TestingRoot) }
        if ($DevelopmentRoot) { $options += @('--development-root', $DevelopmentRoot) }
        if ($ManagedRoot) { $options += @('--managed-root', $ManagedRoot) }
        if ($ExistingRoot) { $options += @('--existing-root', $ExistingRoot) }
    }
    $record = Join-Path $Root 'client.json'
    if (![IO.File]::Exists($record)) { throw 'Initialize Toolchains before running Auto preview.' }
    $client = Get-Content -Raw -LiteralPath $record | ConvertFrom-Json
    if ($client.schema -ne 1 -or $client.sha256 -cnotmatch '^[a-f0-9]{64}$') { throw 'Invalid Toolchains client selection.' }
    $binary = Join-Path $Root "clients/$($client.sha256)/cirnet-toolchains.exe"
    if (![IO.File]::Exists($binary) -or (Get-FileHash -LiteralPath $binary -Algorithm SHA256).Hash -ine $client.sha256) {
        throw 'The selected Toolchains client checksum changed.'
    }
    $previousRoot = $env:CIRNET_TOOLCHAINS_ROOT
    try {
        $env:CIRNET_TOOLCHAINS_ROOT = $Root
        & $binary @options
        if ($LASTEXITCODE) { throw "Workspace setup failed with exit code $LASTEXITCODE." }
    } finally { $env:CIRNET_TOOLCHAINS_ROOT = $previousRoot }
    return
}
$initialized = [IO.File]::Exists((Join-Path $Root 'client.json'))
$useSavedClient = $PreviewOnly -or $Workspace
if ($useSavedClient -and ($Prebuilt -or $BuildFromSource -or $StartService -or $ExistingRoot -or $ManagedRoot -or $DevelopmentRoot -or $TestingRoot -or $Rustup)) {
    throw 'Workspace operations and preview use existing client and storage settings. Run Setup.ps1 separately to initialize or change them.'
}
if ($Workspace -and !$PreviewOnly -and !$PreviewId) {
    throw 'Review Setup.ps1 -Workspace -PreviewOnly first, then supply its fingerprint with -PreviewId.'
}
if ($PreviewId -and (!$Workspace -or $PreviewOnly)) { throw 'Use -PreviewId with workspace execution only.' }
if ($Workspace -and $AdditionalTool) { throw 'Declare workspace tools in the repository toolchain manifest or use -AdditionalTool with a single repository.' }
if (!$initialized -and ($useSavedClient -or ($Repository -and !$Prebuilt -and !$BuildFromSource))) {
    throw 'Initialize Toolchains explicitly with Setup.ps1 before selecting a workspace or repository.'
}
if (!$ExistingRoot -and !$useSavedClient) {
    $ExistingRoot = $env:CIRNET_TOOLCHAINS_EXISTING_ROOT
    for ($directory = Split-Path -Parent $PSScriptRoot; !$ExistingRoot -and $directory; $directory = Split-Path -Parent $directory) {
        $adjacent = Join-Path $directory 'tools-environment'
        if (Test-Path -LiteralPath $adjacent -PathType Container) { $ExistingRoot = $adjacent }
        if ($directory -eq [IO.Path]::GetPathRoot($directory)) { break }
    }
    if ($ExistingRoot -and $ExistingRoot -notmatch '^[A-Za-z]:[\\/]') { throw 'Use an absolute local existing tool directory.' }
}
$lock = $null
if (!$useSavedClient) {
    $null = [IO.Directory]::CreateDirectory($Root)
    $lock = [IO.File]::Open((Join-Path $Root 'bootstrap.lock'), [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
}
$msvcEnvironment = @{}
$oldRustup = $env:RUSTUP_HOME
$oldCargo = $env:CARGO_HOME
$oldTarget = $env:CARGO_TARGET_DIR
$oldBuild = $env:CARGO_BUILD_BUILD_DIR
$oldRoot = $env:CIRNET_TOOLCHAINS_ROOT
$oldManagedRoot = $env:CIRNET_TOOLCHAINS_MANAGED_ROOT
$oldPath = $env:PATH
$oldRustupAuto = $env:RUSTUP_AUTO_INSTALL
$oldDist = $env:RUSTUP_DIST_SERVER
$oldUpdate = $env:RUSTUP_UPDATE_ROOT
$oldBuildRevision = $env:CIRNET_TOOLCHAINS_BUILD_REVISION
$env:RUSTUP_AUTO_INSTALL = '0'

function Assert-Hash([string]$File, [string]$Expected) {
    if (!(Test-Path -LiteralPath $File -PathType Leaf) -or (Get-FileHash -LiteralPath $File -Algorithm SHA256).Hash -ine $Expected) {
        throw "SHA-256 verification failed for $File."
    }
}

function Resolve-VerifiedArtifact([string]$Source, [string]$Expected, [switch]$AllowDownload) {
    if ($Source -notmatch '^https://') {
        $path = (Resolve-Path -LiteralPath $Source).ProviderPath
        Assert-Hash $path $Expected
        return $path
    }
    $uri = [uri]$Source
    if ($uri.Scheme -ne 'https' -or !$uri.IsAbsoluteUri -or $uri.UserInfo) { throw 'Use an HTTPS artifact URL without credentials.' }
    $folder = Join-Path $Root 'bootstrap/downloads'
    $null = [IO.Directory]::CreateDirectory($folder)
    $destination = Join-Path $folder $Expected.ToLowerInvariant()
    if ([IO.File]::Exists($destination)) {
        if ((Get-FileHash -LiteralPath $destination -Algorithm SHA256).Hash -ieq $Expected) { return $destination }
        if (!$AllowDownload) { throw 'The cached bootstrap artifact failed SHA-256 verification.' }
    }
    if (!$AllowDownload) { throw 'The verified bootstrap download is not cached. Supply a local artifact or allow network access.' }
    $temporary = Join-Path $folder ([guid]::NewGuid().ToString('N') + '.tmp')
    try {
        $curl = Join-Path $env:SystemRoot 'System32/curl.exe'
        & $curl -q --fail --silent --show-error --location --proto '=https' --proto-redir '=https' --max-filesize 134217728 --max-time 180 -o $temporary --url $uri.AbsoluteUri
        if ($LASTEXITCODE -ne 0) { throw 'Bootstrap download failed.' }
        Assert-Hash $temporary $Expected
        if ([IO.File]::Exists($destination)) {
            [IO.File]::Replace($temporary, $destination, "$destination.invalid-$([guid]::NewGuid().ToString('N'))")
        } else { [IO.File]::Move($temporary, $destination) }
        return $destination
    } finally {
        if (Test-Path -LiteralPath $temporary) { Remove-Item -LiteralPath $temporary }
    }
}

function Install-PinnedRust([string]$Channel, [string[]]$Components) {
    if ($Channel -notmatch '^\d+\.\d+\.\d+$') { throw 'A numeric Rust channel is required for automatic setup.' }
    if ($Offline) { throw 'Provision the selected Rust toolchain before running offline setup.' }
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
    if (![IO.File]::Exists($vswhere) -or !(& $vswhere -latest -products '*' -version '[17.0,19.0)' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath)) {
        throw 'Install Visual Studio 2022 or 2026 C++ Build Tools and the Windows SDK in the publisher installer, then rerun Setup.ps1.'
    }
    if ([bool]$Rustup -ne [bool]$RustupSha256) { throw 'Specify both Rustup and RustupSha256.' }
    $pin = Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot 'registry/bootstrap.json') | ConvertFrom-Json
    if ($pin.schema -ne 1 -or $pin.rustup.sha256 -cnotmatch '^[a-f0-9]{64}$') { throw 'Invalid Rustup bootstrap pin.' }
    $artifact = if ($Rustup) { $Rustup } else { $pin.rustup.url }
    $hash = if ($Rustup) { $RustupSha256 } else { $pin.rustup.sha256 }
    $env:RUSTUP_HOME = Join-Path $Root 'bootstrap/rustup'
    $env:CARGO_HOME = Join-Path $Root 'bootstrap/cargo'
    $env:RUSTUP_DIST_SERVER = 'https://static.rust-lang.org'
    $env:RUSTUP_UPDATE_ROOT = 'https://static.rust-lang.org/rustup'
    $runner = Join-Path $env:CARGO_HOME 'bin/rustup.exe'
    if (![IO.File]::Exists($runner)) {
        $verified = Resolve-VerifiedArtifact $artifact $hash -AllowDownload
        $installer = Join-Path $Root ('bootstrap/rustup-init-' + $hash.ToLowerInvariant() + '.exe')
        $null = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($installer))
        if (![IO.File]::Exists($installer)) { [IO.File]::Copy($verified, $installer) }
        Assert-Hash $installer $hash
        & $installer -y --no-modify-path --default-host x86_64-pc-windows-msvc --default-toolchain none --profile minimal | Out-Host
        if ($LASTEXITCODE -ne 0 -or ![IO.File]::Exists($runner)) { throw 'Rustup initialization failed.' }
    }
    $target = "$Channel-x86_64-pc-windows-msvc"
    $arguments = @('toolchain','install',$target,'--profile','minimal','--no-self-update')
    foreach ($component in $Components) { $arguments += @('--component', $component) }
    & $runner @arguments | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "Rust toolchain $target could not be provisioned." }
    Join-Path $env:RUSTUP_HOME "toolchains/$target/bin/cargo.exe"
}

function Get-SourceIdentity {
    $names = [Collections.Generic.List[string]]::new()
    $names.AddRange([string[]]@('Cargo.toml','Cargo.lock','build.rs','rust-toolchain.toml'))
    foreach ($dir in 'src','registry') {
        foreach ($file in Get-ChildItem -LiteralPath (Join-Path $PSScriptRoot $dir) -File -Recurse) {
            $names.Add($file.FullName.Substring($PSScriptRoot.Length + 1).Replace('\','/'))
        }
    }
    $names.Sort([StringComparer]::Ordinal)
    $utf8 = [Text.UTF8Encoding]::new($false, $true)
    $stream = [IO.MemoryStream]::new()
    $hash = [Security.Cryptography.SHA256]::Create()
    try {
        foreach ($name in $names) {
            $text = $utf8.GetString([IO.File]::ReadAllBytes((Join-Path $PSScriptRoot $name))).Replace("`r`n","`n")
            $bytes = $utf8.GetBytes($text)
            $header = $utf8.GetBytes("$name`n$($bytes.Length)`n")
            $stream.Write($header,0,$header.Length)
            $stream.Write($bytes,0,$bytes.Length)
        }
        $stream.Position = 0
        [BitConverter]::ToString($hash.ComputeHash($stream)).Replace('-','').ToLowerInvariant()
    } finally { $stream.Dispose(); $hash.Dispose() }
}

function Get-ClientIdentity([string]$Client, [string]$Digest) {
    Assert-Hash $Client $Digest
    $previousPreference = $ErrorActionPreference
    try {
        $ErrorActionPreference = 'Continue'
        $output = & $Client --identity 2>$null
        $exitCode = $LASTEXITCODE
    } finally { $ErrorActionPreference = $previousPreference }
    if ($exitCode -ne 0 -or !$output) { throw 'Client lacks the bootstrap identity contract. Initialize again with a current reviewed prebuilt or -BuildFromSource.' }
    $identity = $output | ConvertFrom-Json
    if ($identity.version -cne $version -or $identity.source_sha256 -cne $sourceIdentity -or $identity.protocol -ne 1 -or
        'workspace_preview' -cnotin $identity.capabilities -or 'tiered_storage' -cnotin $identity.capabilities -or
        'generation_repair' -cnotin $identity.capabilities -or ($SourceRevision -and $identity.revision -cne $SourceRevision)) {
        throw 'Toolchains client does not match the selected source or protocol. Initialize again with a current reviewed prebuilt or -BuildFromSource.'
    }
    $identity
}

function Invoke-ToolchainsRequest([hashtable]$Request, [switch]$ReadOnly) {
    $json = @{version=1; request=$Request} | ConvertTo-Json -Depth 10 -Compress
    $utf8 = [Text.UTF8Encoding]::new($false)
    $arguments = if ($ReadOnly) { 'request --local-preview' } else { 'request --start' }
    $info = [Diagnostics.ProcessStartInfo]::new($exe, $arguments)
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardInput = $true
    $info.RedirectStandardOutput = $true
    $info.StandardOutputEncoding = $utf8
    $process = [Diagnostics.Process]::Start($info)
    try {
        $bytes = $utf8.GetBytes($json)
        $process.StandardInput.BaseStream.Write($bytes, 0, $bytes.Length)
        $process.StandardInput.Close()
        $output = $process.StandardOutput.ReadToEndAsync()
        if (!$process.WaitForExit(90000)) {
            $process.Kill()
            throw 'Toolchains request timed out.'
        }
        $reply = $output.GetAwaiter().GetResult() | ConvertFrom-Json
        if ($process.ExitCode -ne 0 -or !$reply.ok) { throw "Toolchains request failed. $($reply.error.message)" }
        $reply.result
    } finally { $process.Dispose() }
}

function Update-ToolchainsJson([string]$Path, $Value) {
    $temporary = Join-Path ([IO.Path]::GetDirectoryName($Path)) ([guid]::NewGuid().ToString('N') + '.tmp')
    try {
        [IO.File]::WriteAllText($temporary, ($Value | ConvertTo-Json -Depth 32))
        if ([IO.File]::Exists($Path)) {
            [IO.File]::Replace($temporary, $Path, "$Path.before-" + [guid]::NewGuid().ToString('N'))
        } else { [IO.File]::Move($temporary, $Path) }
    } finally {
        if (Test-Path -LiteralPath $temporary) { Remove-Item -LiteralPath $temporary }
    }
}

function Submit-SetupPlan([hashtable]$Profile, $Plan) {
    $job = Invoke-ToolchainsRequest @{ action='submit'; profile=$Profile; operation='setup'; offline=[bool]$Offline; preview=$Plan.fingerprint }
    Wait-SetupJob $job
}

function Wait-SetupJob($job) {
    $deadline = [DateTime]::UtcNow.AddMinutes(45)
    do {
        if ([DateTime]::UtcNow -gt $deadline) { throw "Toolchains setup job $($job.id) is still running. Use cnl tools job to reconnect." }
        Start-Sleep -Milliseconds 500
        $job = Invoke-ToolchainsRequest @{action='job';id=$job.id}
    } while ($job.phase -in @('queued','running','cancelling'))
    $job
}

function Test-Rust([string]$Cargo, [string]$Channel) {
    if (!$Cargo -or !(Test-Path -LiteralPath $Cargo -PathType Leaf)) { return $false }
    $version = & $Cargo --version
    ($LASTEXITCODE -eq 0 -and [string]$version -match ('^cargo ' + [regex]::Escape($Channel) + '(?:\s|$)'))
}

try {
    $sourcePin = Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot 'rust-toolchain.toml')
    $channel = [regex]::Match($sourcePin, '(?m)^channel = "(\d+\.\d+\.\d+)"\r?$').Groups[1].Value
    if (!$channel) { throw 'The pinned Rust channel is missing.' }
    $version = [regex]::Match((Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot 'Cargo.toml')),
        '(?m)^version = "([^"]+)"\r?$').Groups[1].Value
    if (!$version) { throw 'The Toolchains client version is missing.' }
    $sourceIdentity = Get-SourceIdentity
    if ($PreviewOnly -and !$Workspace -and !$Repository) { throw 'Select -Workspace or -Repository for preview.' }
    $clientRecord = Join-Path $Root 'client.json'
    $selected = if ([IO.File]::Exists($clientRecord)) { Get-Content -Raw -LiteralPath $clientRecord | ConvertFrom-Json }
    if ($PSCmdlet.ParameterSetName -eq 'Prebuilt') {
        $source = Resolve-VerifiedArtifact $Prebuilt $PrebuiltSha256 -AllowDownload:(!$Offline)
        $sha256 = $PrebuiltSha256.ToLowerInvariant()
        if ($PrebuiltVersion) { $version = $PrebuiltVersion }
        $sourceKind = 'prebuilt'
    } elseif (!$BuildFromSource -and $selected -and $selected.schema -eq 1 -and $selected.kind -in @('prebuilt','source') -and
        $selected.version -match '^\d+\.\d+\.\d+(?:[-+][A-Za-z0-9.+-]+)?$' -and $selected.sha256 -cmatch '^[a-f0-9]{64}$') {
        $sha256 = $selected.sha256
        $source = Join-Path $Root "clients/$sha256/cirnet-toolchains.exe"
        Assert-Hash $source $sha256
        $sourceKind = $selected.kind
    } else {
        if ($useSavedClient) { throw 'Initialize a compatible Toolchains client with Setup.ps1 before using workspace setup or preview.' }
        $sourceKind = 'source'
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
                $cargoPath = Install-PinnedRust $channel @('rustfmt','clippy')
                if (!(Test-Rust $cargoPath $channel)) { throw 'Rust provisioning failed.' }
            }

            if ($env:VSCMD_ARG_TGT_ARCH -ne 'x64') {
                $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
                if (!(Test-Path -LiteralPath $vswhere -PathType Leaf)) { throw 'Install the x64 MSVC Build Tools and Windows SDK or use a verified prebuilt executable.' }
                $vs = & $vswhere -latest -products '*' -version '[17.0,19.0)' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
                if (!$vs) { throw 'An x64 MSVC Build Tools installation is required for source bootstrap.' }
                $dev = Join-Path $vs 'Common7/Tools/VsDevCmd.bat'
                if (![IO.File]::Exists($dev)) { throw 'Visual Studio Build Tools is missing Common7/Tools/VsDevCmd.bat.' }
                # cmd.exe /s strips the outer quotes. Pass them unchanged and expand the path in the child.
                $cmd = Join-Path $env:SystemRoot 'System32/cmd.exe'
                $arguments = '/d /s /v:off /c ""%CIRNET_BOOTSTRAP_VSDEVCMD%" -arch=amd64 -host_arch=amd64 >nul && set"'
                $start = [Diagnostics.ProcessStartInfo]::new($cmd, $arguments)
                $start.UseShellExecute = $false
                $start.RedirectStandardOutput = $true
                $start.EnvironmentVariables['CIRNET_BOOTSTRAP_VSDEVCMD'] = $dev
                $process = [Diagnostics.Process]::Start($start)
                try {
                    $output = $process.StandardOutput.ReadToEndAsync()
                    if (!$process.WaitForExit(120000)) {
                        $process.Kill()
                        throw 'Visual Studio x64 environment initialization timed out.'
                    }
                    if ($process.ExitCode -ne 0) {
                        throw "Visual Studio x64 environment initialization failed (exit $($process.ExitCode))."
                    }
                    $settings = $output.GetAwaiter().GetResult() -split '\r?\n'
                    if ($settings -notcontains 'VSCMD_ARG_TGT_ARCH=x64') {
                        throw 'Visual Studio did not initialize the x64 target environment.'
                    }
                } finally { $process.Dispose() }
                foreach ($line in $settings) {
                    if ($line -match '^(PATH|INCLUDE|LIB|LIBPATH|VCToolsInstallDir|WindowsSdkDir|WindowsSDKVersion)=(.*)$') {
                        $msvcEnvironment[$Matches[1]] = [Environment]::GetEnvironmentVariable($Matches[1])
                        [Environment]::SetEnvironmentVariable($Matches[1], $Matches[2])
                    }
                }
            }

            if (!$env:WindowsSdkDir -or !$env:WindowsSDKVersion -or !(Get-Command link.exe -CommandType Application -ErrorAction SilentlyContinue)) {
                throw 'Select the Visual Studio x64 C++ Build Tools and Windows SDK, or use a verified prebuilt executable.'
            }
            $sdk = Join-Path $env:WindowsSdkDir ('Lib/' + $env:WindowsSDKVersion.TrimEnd([char]92,[char]47))
            foreach ($library in 'um/x64/kernel32.lib','ucrt/x64/ucrt.lib') {
                if (![IO.File]::Exists((Join-Path $sdk $library))) { throw 'The selected Windows SDK lacks its x64 link libraries.' }
            }
            $env:CARGO_TARGET_DIR = Join-Path $Root 'bootstrap/target'
            $env:CARGO_BUILD_BUILD_DIR = $env:CARGO_TARGET_DIR
            $env:PATH = ([IO.Path]::GetDirectoryName($cargoPath)) + [IO.Path]::PathSeparator + $env:PATH
            $argsForCargo = @('build', '--locked', '--release', '--bin', 'cirnet-toolchains')
            if ($Offline) { $argsForCargo += '--offline' }
            if ($SourceRevision) {
                $git = Get-Command git.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
                if (!$git -or (& $git.Source -C $PSScriptRoot rev-parse --verify HEAD) -cne $SourceRevision -or $LASTEXITCODE -ne 0) {
                    throw 'The source checkout does not match -SourceRevision. Use Git to verify the selected checkout first.'
                }
                $changes = & $git.Source -C $PSScriptRoot status --porcelain --untracked-files=normal
                if ($LASTEXITCODE -ne 0 -or $changes) {
                    throw 'Building a revision-pinned Toolchains client requires a clean checkout.'
                }
            }
            $env:CIRNET_TOOLCHAINS_BUILD_REVISION = if ($SourceRevision) { $SourceRevision } else { $null }
            & $cargoPath @argsForCargo
            if ($LASTEXITCODE -ne 0) { throw "Toolchains build failed with exit code $LASTEXITCODE." }
            $source = Join-Path $env:CARGO_TARGET_DIR 'release/cirnet-toolchains.exe'
            $sha256 = (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash.ToLowerInvariant()
        } finally { Pop-Location }
    }

    $identity = Get-ClientIdentity $source $sha256
    if ($useSavedClient) {
        $exe = $source
        $env:CIRNET_TOOLCHAINS_ROOT = $Root
        if ($Workspace) {
            $scope = (Resolve-Path -LiteralPath $WorkspaceRoot).ProviderPath
            $request = @{root=$scope;repositories=@($Repository | Where-Object { $_ });offline=[bool]$Offline}
            if ($PreviewOnly) {
                Invoke-ToolchainsRequest ($request + @{action='workspace';preview=$true}) -ReadOnly
            } else {
                $submission = Invoke-ToolchainsRequest ($request + @{action='workspace_submit';preview=$PreviewId})
                $jobs = @(foreach ($job in $submission.jobs) {
                    if (!$job.id) { $job; continue }
                    try { Wait-SetupJob $job }
                    catch { [pscustomobject]@{id=$job.id; error=$_.Exception.Message} }
                })
                $submission.jobs = $jobs
                $outcome = $null
                if ($jobs.Count -gt 0) {
                    $outcome = (Invoke-ToolchainsRequest @{action='workspace_jobs';fingerprint=$PreviewId}).outcome
                }
                $ready = ($jobs.Count -gt 0 -and
                    $submission.failed_to_queue -eq 0 -and
                    $submission.summary.repository_errors -eq 0 -and
                    !$submission.summary.unconfigured_repositories -and
                    $submission.summary.blocked_discovery -eq 0 -and
                    @($jobs | Where-Object { $_.phase -ne 'succeeded' }).Count -eq 0)
                if ($outcome) {
                    $ready = $ready -and $outcome.ready
                    $submission | Add-Member -NotePropertyName outcome -NotePropertyValue $outcome -Force
                }
                $submission | Add-Member -NotePropertyName ready -NotePropertyValue $ready -Force
                $submission
            }
        } else {
            foreach ($checkout in $Repository) {
                $profile = @{repository=(Resolve-Path -LiteralPath $checkout).ProviderPath}
                if ($AdditionalTool) { $profile.additional_tools = $AdditionalTool }
                Invoke-ToolchainsRequest @{action='preview';profile=$profile;operation='setup';offline=[bool]$Offline} -ReadOnly
            }
        }
        return
    }
    $install = Join-Path $Root "clients/$sha256"
    $null = [IO.Directory]::CreateDirectory($install)
    $exe = Join-Path $install 'cirnet-toolchains.exe'
    if (![IO.File]::Exists($exe) -or (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash -ine $sha256) {
        $temporary = Join-Path $install ([guid]::NewGuid().ToString('N') + '.tmp')
        try {
            Copy-Item -LiteralPath $source -Destination $temporary
            Assert-Hash $temporary $sha256
            if ([IO.File]::Exists($exe)) {
                [IO.File]::Replace($temporary, $exe, "$exe.invalid-$([guid]::NewGuid().ToString('N'))")
            } else { [IO.File]::Move($temporary, $exe) }
        } finally {
            if (Test-Path -LiteralPath $temporary) { Remove-Item -LiteralPath $temporary }
        }
    }
    Assert-Hash $exe $sha256
    $changedClient = !$selected -or $selected.sha256 -cne $sha256 -or $selected.source_sha256 -cne $identity.source_sha256
    $env:CIRNET_TOOLCHAINS_ROOT = $Root
    if ($changedClient) {
        & $exe --bootstrap-ready
        if ($LASTEXITCODE) { throw 'Replacement service is not ready. The previous client selection was retained.' }
        Update-ToolchainsJson $clientRecord @{schema=1; kind=$sourceKind; version=$version; sha256=$sha256; source_sha256=$identity.source_sha256; revision=$identity.revision; protocol=$identity.protocol; capabilities=$identity.capabilities}
    }
    if ($AutoBootstrap) { return }

    $config = Join-Path $Root 'config.json'
    if ($ManagedRoot) {
        $ManagedRoot = [IO.Path]::GetFullPath($ManagedRoot)
        if (![IO.Directory]::Exists($ManagedRoot)) { throw 'Select an existing local managed tool directory.' }
    }
    $settings = if ([IO.File]::Exists($config)) {
        Get-Content -Raw -LiteralPath $config | ConvertFrom-Json
    } else { [pscustomobject]@{} }
    $defaultRoot = Join-Path $env:LOCALAPPDATA 'CIRNETLAB/Toolchains'
    $tiered = $DevelopmentRoot -or $TestingRoot -or $settings.testing_root -or
        ($Root -ieq $defaultRoot -and !$ManagedRoot -and !$settings.managed_root)
    if ($tiered) {
        if (!$TestingRoot) {
            $TestingRoot = if ($settings.testing_root) { $settings.testing_root } elseif ($ExistingRoot) { $ExistingRoot }
                elseif ($ManagedRoot) { $ManagedRoot } else { Join-Path $env:LOCALAPPDATA 'CIRNETLAB/TestingTools' }
        }
        $TestingRoot = [IO.Path]::GetFullPath($TestingRoot)
        $retained = Join-Path $TestingRoot '.cirnet-toolchains/storage.json'
        if ([IO.File]::Exists($retained)) {
            $layout = Get-Content -Raw -LiteralPath $retained | ConvertFrom-Json
            if ($layout.schema -ne 1 -or $layout.testing_root -ine $TestingRoot) { throw 'Retained tool storage record does not match the selected testing root.' }
            if (!$ExistingRoot -and $layout.existing_root -match '^[A-Za-z]:[\\/]') { $ExistingRoot = $layout.existing_root }
        }
        if (!$DevelopmentRoot) {
            $DevelopmentRoot = $settings.development_root
        }
        foreach ($store in $DevelopmentRoot,$TestingRoot) {
            if (!$store) { continue }
            if ($store -notmatch '^[A-Za-z]:[\\/]') { throw 'Tier storage must be an absolute local drive path.' }
            $null = [IO.Directory]::CreateDirectory($store)
        }
    }
    if ($Repository -and !$tiered -and !$ManagedRoot -and !$settings.managed_root -and $ExistingRoot -and (Test-Path -LiteralPath $ExistingRoot -PathType Container)) {
        $ManagedRoot = [IO.Path]::GetFullPath($ExistingRoot)
    }
    $configChanged = $false
    foreach ($entry in @(@{key='existing_root'; value=$ExistingRoot}, @{key='managed_root'; value=$ManagedRoot}, @{key='development_root'; value=$DevelopmentRoot}, @{key='testing_root'; value=$TestingRoot})) {
        if (!$entry.value) { continue }
        $property = $settings.PSObject.Properties[$entry.key]
        $value = [IO.Path]::GetFullPath($entry.value)
        if ($property -and $property.Value) {
            if ($entry.key -ne 'existing_root' -and $property.Value -ine $value) {
                throw "A different $($entry.key) is already configured. Review and edit config.json explicitly."
            }
            continue
        }
        $settings | Add-Member -NotePropertyName $entry.key -NotePropertyValue $value -Force
        $configChanged = $true
    }
    if ($configChanged) {
        $temporary = Join-Path $Root ([guid]::NewGuid().ToString('N') + '.tmp')
        try {
            $json = $settings | ConvertTo-Json -Depth 32
            [IO.File]::WriteAllText($temporary, $json)
            if ([IO.File]::Exists($config)) {
                $backup = Join-Path $Root ('config.before-setup-' + [guid]::NewGuid().ToString('N') + '.json')
                [IO.File]::Replace($temporary, $config, $backup)
            }
            else { [IO.File]::Move($temporary, $config) }
        } finally {
            if (Test-Path -LiteralPath $temporary) { Remove-Item -LiteralPath $temporary }
        }
    }

    if ($tiered -and ![IO.File]::Exists($retained)) {
        $null = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($retained))
        Update-ToolchainsJson $retained @{schema=1; testing_root=$TestingRoot; existing_root=$settings.existing_root}
    }
    $env:CIRNET_TOOLCHAINS_ROOT = $Root
    if ($ManagedRoot) { $env:CIRNET_TOOLCHAINS_MANAGED_ROOT = $ManagedRoot }
    $service = $null
    $results = @()
    if ($StartService -or $Repository) { $service = Invoke-ToolchainsRequest @{action='status'} }
    foreach ($checkout in $Repository) {
        try {
            $path = (Resolve-Path -LiteralPath $checkout).ProviderPath
            $profile = @{repository=$path}
            $tools = @($AdditionalTool | Where-Object { $_ } | Sort-Object -Unique)
            if ($tools.Count) { $profile.additional_tools = $tools }
            $preview = @{action='preview'; profile=$profile; operation='setup'; offline=[bool]$Offline}
            $plan = Invoke-ToolchainsRequest $preview
            $installerReview = @($plan.steps | Where-Object requires_approval)
            if ($installerReview.Count) {
                Write-Warning "$path requires individual installer approval. Independent steps will run. Review the remaining plan with cnl tools setup."
            }
            $job = Submit-SetupPlan $profile $plan
            $pending = $job.pending
            $owners = @($plan.steps | Where-Object { $_.owner_action -or $_.requires_approval })
            if ($job.phase -ne 'succeeded') {
                Write-Warning "Setup for $path ended with job $($job.id) $($job.phase). $($job.error)"
                if ($pending) {
                    foreach ($entry in $pending.PSObject.Properties) { Write-Warning "$($entry.Name): $($entry.Value)" }
                }
            }
            if ($AddToUserPath -and $job.phase -eq 'succeeded') {
                $environment = Invoke-ToolchainsRequest (@{action='resolve'} + $profile)
                $inventory = Invoke-ToolchainsRequest @{action='tier_inventory';tier='development'}
                $ids = @($inventory.tools | ForEach-Object { $_.tool })
                $paths = @(foreach ($tool in $environment.tools) {
                    if ($tool.tool -in $ids) { [IO.Path]::GetDirectoryName(($tool.executable -replace '^\\\\\?\\', '')) }
                })
                $userPath = [Environment]::GetEnvironmentVariable('Path','User')
                $combined = @($userPath -split ';' | Where-Object { $_ })
                foreach ($entry in $paths) { if ($entry -notin $combined) { $combined += $entry } }
                if (($combined -join ';') -ne $userPath) { [Environment]::SetEnvironmentVariable('Path',($combined -join ';'),'User') }
            }
            $results += [pscustomobject]@{ repository=$path; preview=$plan; job=$job; ownerActions=$owners; ready=($job.phase -eq 'succeeded') }
        } catch {
            if ($Repository.Count -eq 1) { throw }
            $results += [pscustomobject]@{ repository=$checkout; error=$_.Exception.Message; ready=$false }
        }
    }
    [pscustomobject]@{ executable=$exe; version=$version; sha256=$sha256; root=$Root; managedRoot=$settings.managed_root; developmentRoot=$settings.development_root; testingRoot=$settings.testing_root; service=$service; repositories=$results }
} finally {
    if ($msvcEnvironment) {
        foreach ($item in $msvcEnvironment.GetEnumerator()) { [Environment]::SetEnvironmentVariable($item.Key, $item.Value) }
    }
    $env:CIRNET_TOOLCHAINS_ROOT = $oldRoot
    $env:CIRNET_TOOLCHAINS_MANAGED_ROOT = $oldManagedRoot
    $env:RUSTUP_HOME = $oldRustup
    $env:CARGO_HOME = $oldCargo
    $env:CARGO_TARGET_DIR = $oldTarget
    $env:CARGO_BUILD_BUILD_DIR = $oldBuild
    $env:PATH = $oldPath
    $env:RUSTUP_AUTO_INSTALL = $oldRustupAuto
    $env:RUSTUP_DIST_SERVER = $oldDist
    $env:RUSTUP_UPDATE_ROOT = $oldUpdate
    $env:CIRNET_TOOLCHAINS_BUILD_REVISION = $oldBuildRevision
    if ($lock) { $lock.Dispose() }
}
