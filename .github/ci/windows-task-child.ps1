#requires -Version 7.4
param(
    [Parameter(Mandatory)][ValidateSet('Preflight','Verify')][string]$Mode,
    [Parameter(Mandatory)][ValidateSet('S4U','Local')][string]$Logon,
    [Parameter(Mandatory)][string]$Root,
    [Parameter(Mandatory)][string]$Sid
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$logs = Join-Path $Root 'logs'
Start-Transcript -LiteralPath (Join-Path $logs "$Mode-transcript.log") | Out-Null
try {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = [Security.Principal.WindowsPrincipal]::new($identity)
    $groups = @($identity.Groups | ForEach-Object Value)
    $settings = Get-Content -LiteralPath (Join-Path $Root 'inputs.json') -Raw | ConvertFrom-Json -AsHashtable
    $expectedDirectory = Join-Path $Root 'work'
    $token = [ordered]@{
        sid = $identity.User.Value
        batch = $groups -contains 'S-1-5-3'
        interactive = $groups -contains 'S-1-5-4'
        administrator = ($groups -contains 'S-1-5-32-544') -or
            $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
        native_profile = $env:USERPROFILE
        working_directory = (Get-Location).Path
        powershell = $PSVersionTable.PSVersion.ToString()
        process_architecture = [Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture.ToString()
    }
    $token | ConvertTo-Json | Set-Content (Join-Path $logs "$Mode-token.json")
    $logonMatches = if ($Logon -eq 'S4U') { $token.batch -and !$token.interactive }
        else { $token.interactive -and !$token.batch }
    if ($token.sid -cne $Sid -or !$logonMatches -or $token.administrator -or
        $token.working_directory -ine $expectedDirectory -or $token.process_architecture -ne 'X64') {
        throw "PowerShell did not start as the expected non-administrator Windows user ($Logon)."
    }

    $profileRoot = Join-Path $Root 'profile'
    $env:USERPROFILE = $profileRoot
    $env:HOME = $profileRoot
    $env:HOMEDRIVE = [IO.Path]::GetPathRoot($profileRoot).TrimEnd('\')
    $env:HOMEPATH = $profileRoot.Substring($env:HOMEDRIVE.Length)
    $env:LOCALAPPDATA = Join-Path $profileRoot 'AppData/Local'
    $env:APPDATA = Join-Path $profileRoot 'AppData/Roaming'
    $env:TEMP = Join-Path $Root 'tmp'
    $env:TMP = $env:TEMP
    $env:CARGO_HOME = Join-Path $Root 'cargo'
    $env:RUSTUP_HOME = Join-Path $Root 'rustup'
    $env:RUSTUP_AUTO_INSTALL = '0'
    $env:CARGO_NET_OFFLINE = 'true'
    $env:CARGO_INCREMENTAL = '0'
    $env:CARGO_TERM_COLOR = 'never'
    $targetDir = Join-Path $Root 'target'
    $env:CARGO_TARGET_DIR = $targetDir
    $env:CI_LOGS = $logs
    $env:CI_SCRATCH = Join-Path $Root 'scratch'
    $env:PATH = (@((Join-Path $env:CARGO_HOME 'bin'), $PSHOME) + $settings.toolPaths +
        @(Join-Path $env:SystemRoot 'System32'; $env:SystemRoot)) -join ';'
    foreach ($directory in $env:LOCALAPPDATA,$env:APPDATA,$env:TMP,$env:CARGO_HOME,
        $env:RUSTUP_HOME,$env:CARGO_TARGET_DIR,$env:CI_SCRATCH) {
        New-Item -ItemType Directory -Path $directory -Force | Out-Null
        $probe = Join-Path $directory ([guid]::NewGuid().ToString('N'))
        [IO.File]::WriteAllText($probe, 'ci')
        if ([IO.File]::ReadAllText($probe) -cne 'ci') { throw "Read/write probe failed: $directory" }
        Remove-Item -LiteralPath $probe
    }
    if ($Mode -eq 'Preflight') {
        $probe = Join-Path $expectedDirectory ([guid]::NewGuid().ToString('N'))
        try {
            [IO.File]::WriteAllText($probe, 'unexpected write')
            Remove-Item -LiteralPath $probe
            throw 'The standard account can modify the staged source directory.'
        } catch {
            if ($_.Exception.GetBaseException() -isnot [UnauthorizedAccessException]) { throw }
            'Staged source directory is read-only to the standard account.'
        }
        & git --version
        if ($LASTEXITCODE -ne 0) { throw 'Git cannot start under the scheduled token.' }
        & cmake --version
        if ($LASTEXITCODE -ne 0) { throw 'CMake cannot start under the scheduled token.' }
        "PowerShell, $Logon identity, PATH and local storage verified."
        exit 73
    }

    $source = Join-Path $expectedDirectory 'source'
    $env:CI_CLI_ROOT = Join-Path $expectedDirectory 'cli'
    $env:CI_TESTING_ROOT = Join-Path $expectedDirectory 'testing'
    $env:CI_TARGET = $settings.target
    $env:CIRNET_TOOLCHAINS_BUILD_REVISION = $settings.revision
    $env:CLI_REVISION = $settings.cliRevision
    $env:TESTING_REVISION = $settings.testingRevision
    $env:SOURCE_DATE_EPOCH = $settings.sourceDateEpoch
    $env:CARGO_ENCODED_RUSTFLAGS = "--remap-path-prefix=$source=/cirnet/source"
    Set-Location -LiteralPath $source
    $results = [ordered]@{checks='NOT_RUN';build='NOT_RUN';smoke='NOT_RUN'}
    try {
        foreach ($stage in 'Checks','Build','Smoke') {
            $key = $stage.ToLowerInvariant()
            $results[$key] = 'FAIL'
            $results | ConvertTo-Json | Set-Content (Join-Path $logs 'windows-verification.json')
            if ($stage -eq 'Checks') {
                $rustHome = & rustup show home
                if ($LASTEXITCODE -ne 0 -or $rustHome -ine $env:RUSTUP_HOME) { throw 'Rustup home differs from the isolated input.' }
                $rust = & rustc -vV
                if ($LASTEXITCODE -ne 0 -or $rust -cnotcontains "host: $env:CI_TARGET" -or
                    $rust -cnotcontains "release: $($settings.rustVersion)") { throw 'Unexpected Rust compiler in scheduled verification.' }
                & cargo --version
                if ($LASTEXITCODE -ne 0) { throw 'Cargo is unavailable under the scheduled token.' }
                foreach ($entry in @(@($source,$settings.revision),@($env:CI_CLI_ROOT,$settings.cliRevision),
                    @($env:CI_TESTING_ROOT,$settings.testingRevision))) {
                    $head = & git -C $entry[0] rev-parse HEAD
                    if ($LASTEXITCODE -ne 0 -or $head -cne $entry[1]) { throw "Cannot read pinned Git checkout: $($entry[0])." }
                }
                [ordered]@{
                    rustc = $rust; rustup_home = $rustHome; cargo_home = $env:CARGO_HOME
                    path = $env:PATH; profile = $env:USERPROFILE; working_directory = $source
                } | ConvertTo-Json | Set-Content (Join-Path $logs 'Verify-environment.json')
            }
            if ($stage -eq 'Smoke') {
                $binary = Join-Path $targetDir 'release/cirnet-toolchains.exe'
                $digest = (Get-FileHash -LiteralPath $binary).Hash.ToLowerInvariant()
            }
            & (Join-Path $source '.github/ci/verify.ps1') $stage
            if ($stage -eq 'Smoke') {
                if ((Get-FileHash -LiteralPath $binary).Hash -ine $digest) {
                    throw 'The Windows executable changed during the smoke test.'
                }
                $digest | Set-Content (Join-Path $logs 'verified-windows-binary.sha256')
            }
            $results[$key] = 'PASS'
        }
    } finally {
        $results | ConvertTo-Json | Set-Content (Join-Path $logs 'windows-verification.json')
    }
} catch {
    Write-Error -ErrorRecord $_ -ErrorAction Continue
    exit 1
} finally {
    Stop-Transcript | Out-Null
}
exit 0
