#requires -Version 7.4
param(
    [Parameter(Mandatory)][string]$Testing,
    [Parameter(Mandatory)][string]$Logs
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$suffix = if ($IsWindows) { '.exe' } else { '' }
$binary = Join-Path $env:CARGO_TARGET_DIR "release/cirnet-toolchains$suffix"
$cnl = Join-Path $env:CARGO_TARGET_DIR "release/cnl$suffix"
$pwsh = (Get-Process -Id $PID).Path
$base = if ($env:CI_SCRATCH) { $env:CI_SCRATCH } else { $env:RUNNER_TEMP }
$scratch = Join-Path $base "tc-$([guid]::NewGuid().ToString('N').Substring(0, 10))"
$state = Join-Path $scratch 'state'
$workspace = Join-Path $scratch 'workspace'
$fixture = Join-Path $workspace 'renamed-checkout'
$development = Join-Path $scratch 'development'
$tools = Join-Path $scratch 'tools-environment'
$store = Join-Path $scratch 'testing-storage'
New-Item -ItemType Directory -Path $fixture,$development,$tools,$store | Out-Null
$sha = (Get-FileHash -LiteralPath $binary).Hash.ToLowerInvariant()
$env:CIRNET_TOOLCHAINS_ROOT = $state
$env:CIRNET_TOOLCHAINS_IDLE_SECONDS = '60'
$env:CIRNET_TESTING_MANAGED_TOOLS = '1'
$env:CIRNET_STORAGE = $store
foreach ($prefix in 'CIRNET','NETCIRCUIT') {
    Get-ChildItem Env: | Where-Object Name -like "$($prefix)_ARTIFACTS_*" | ForEach-Object {
        [Environment]::SetEnvironmentVariable($_.Name, $null)
    }
}

function Assert-Smoke([bool]$Condition, [string]$Message) {
    if (!$Condition) { throw $Message }
}

function Call-Smoke([string]$Name, [string]$Program, [string[]]$Arguments, [string]$InputJson, [switch]$Reject) {
    $output = if ($PSBoundParameters.ContainsKey('InputJson')) {
        $InputJson | & $Program @Arguments 2>&1
    } else {
        & $Program @Arguments 2>&1
    }
    $exitCode = $LASTEXITCODE
    $output | Set-Content (Join-Path $Logs "$Name.log")
    Assert-Smoke (($exitCode -eq 0) -ne [bool]$Reject) "$Name exited $exitCode. $($output -join ' ')"
    $output
}

function Send-Request([hashtable]$Action, [string]$Name, [switch]$Reject, [switch]$NoStart, [int]$Version = 1) {
    $payload = @{version = $Version; request = $Action} | ConvertTo-Json -Compress -Depth 16
    $mode = if ($NoStart) { @('request') } else { @('request','--start') }
    $reply = Call-Smoke $Name $env:CIRNET_TOOLCHAINS_EXE $mode $payload | ConvertFrom-Json -AsHashtable
    Assert-Smoke ($reply.version -eq 1 -and ($reply.ok -ne [bool]$Reject)) "$Name protocol result: $($reply | ConvertTo-Json -Compress -Depth 8)"
    if ($Reject) { return $reply.error }
    $reply.result
}

function Wait-Job([long]$Id, [string]$Name) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $job = Send-Request @{action = 'job'; id = $Id} "$Name-job"
        if ($job.phase -notin 'queued','running','cancelling') {
            Assert-Smoke ($job.phase -ceq 'succeeded' -and (Test-Path -LiteralPath $job.environment_lock)) "$Name ended $($job.phase). $($job.error)"
            return
        }
        Start-Sleep -Milliseconds 250
    } while ($clock.Elapsed.TotalSeconds -lt 45)
    throw "$Name did not complete within 45 seconds."
}

function Stop-Service {
    $null = Send-Request @{action = 'stop'} 'service-stop' -NoStart
    for ($attempt = 0; $attempt -lt 40; $attempt++) {
        $reply = @{version = 1; request = @{action = 'status'}} | ConvertTo-Json -Compress |
            & $env:CIRNET_TOOLCHAINS_EXE request | ConvertFrom-Json -AsHashtable
        if (!$reply.ok -and $reply.error.code -ceq 'service_unavailable') { return }
        Start-Sleep -Milliseconds 200
    }
    throw 'The isolated Toolchains service did not stop.'
}

$identity = Call-Smoke 'binary-identity' $binary @('--identity') | ConvertFrom-Json -AsHashtable
Assert-Smoke ($identity.protocol -eq 1 -and $identity.revision -ceq $env:CIRNET_TOOLCHAINS_BUILD_REVISION) 'Release client has the wrong source revision or protocol.'
$null = Call-Smoke 'binary-version' $binary @('--version')
$null = Call-Smoke 'fixture-init' 'git' @('init','-q',$fixture)
$null = Call-Smoke 'fixture-origin' 'git' @('-C',$fixture,'remote','add','origin','https://github.com/cirnetlab/toolchains-ci-fixture.git')
# Pin to the host's CMake so Update can exercise reuse entirely offline.
$cmakeVersion = [regex]::Match((& cmake --version | Select-Object -First 1), '\d+\.\d+\.\d+').Value
Assert-Smoke ($cmakeVersion -ne '') 'The host CMake version is missing.'
@{schema = 1; tools = @{cmake = @{exact = $cmakeVersion}}} | ConvertTo-Json -Depth 6 |
    Set-Content (Join-Path $fixture 'cirnet-toolchain.json')
$null = Call-Smoke 'fixture-commit' 'git' @('-C',$fixture,'-c','user.name=Toolchains CI','-c','user.email=ci@example.invalid',
    'add','cirnet-toolchain.json')
$null = Call-Smoke 'fixture-revision' 'git' @('-C',$fixture,'-c','user.name=Toolchains CI','-c','user.email=ci@example.invalid',
    '-c','commit.gpgsign=false','commit','-qm','Fixture manifest')
$wrong = '0' * 64
try {
    if ($IsWindows) {
        $setup = @('-NoProfile','-NonInteractive','-File',(Join-Path $PWD 'Setup.ps1'),'-Root',$state,'-Prebuilt',$binary,
            '-TestingRoot',$tools,'-DevelopmentRoot',$development,'-ExistingRoot',$tools,'-Offline','-StartService','-PrebuiltSha256')
        $rejected = Call-Smoke 'bootstrap-reject' $pwsh ($setup + $wrong) -Reject
        $null = Call-Smoke 'bootstrap' $pwsh ($setup + $sha)
        $null = Call-Smoke 'bootstrap-preview' $pwsh @('-NoProfile','-NonInteractive','-File',(Join-Path $PWD 'Setup.ps1'),
            '-Root',$state,'-Auto','-PreviewOnly','-Offline','-WorkspaceRoot',$workspace)
    } else {
        $setup = @('./setup.sh','--auto','--offline','--root',$state,'--workspace-root',$workspace,
            '--testing-root',$tools,'--development-root',$development,'--existing-root',$tools,'--prebuilt',$binary,'--sha256')
        $rejected = Call-Smoke 'bootstrap-reject' 'bash' ($setup + $wrong) -Reject
        $null = Call-Smoke 'bootstrap' 'bash' ($setup + $sha) ''
        $null = Call-Smoke 'bootstrap-preview' 'bash' @('./setup.sh','--auto','--offline','--root',$state,'--workspace-root',$workspace,'--preview')
    }
    Assert-Smoke (($rejected -join ' ') -match 'SHA-256') 'Bootstrap rejected the input for a reason other than integrity.'
    $installed = Join-Path $state "clients/$sha/cirnet-toolchains$suffix"
    $selection = Get-Content (Join-Path $state 'client.json') -Raw | ConvertFrom-Json -AsHashtable
    Assert-Smoke ($identity.source_sha256 -cmatch '^[a-f0-9]{64}$' -and $selection.source_sha256 -ceq $identity.source_sha256) 'Bootstrap and the Rust build disagree on the source digest.'
    Assert-Smoke ($selection.sha256 -ceq $sha -and (Get-FileHash -LiteralPath $installed).Hash -ieq $sha) 'Bootstrap did not activate the verified binary.'
    $env:CIRNET_TOOLCHAINS_EXE = $installed
    $env:CIRNET_TOOLCHAINS_SHA256 = $sha

    $status = Send-Request @{action = 'status'} 'service-status'
    Assert-Smoke ($status.client_matches_service -and $status.service.sha256 -ceq $sha) 'IPC reached the wrong service binary.'
    $wrongProtocol = Send-Request @{action = 'status'} 'protocol-reject' -Reject -Version 999
    Assert-Smoke ($wrongProtocol.code -ceq 'unsupported_version') 'The service did not reject the unsupported protocol version.'
    $preview = Send-Request @{action = 'workspace'; root = $workspace; preview = $true; offline = $true} 'workspace-preview'
    $null = Send-Request @{action = 'workspace_submit'; root = $workspace; preview = $wrong; offline = $true} 'stale-preview' -Reject
    $started = Send-Request @{action = 'workspace_submit'; root = $workspace; preview = $preview.fingerprint; offline = $true} 'workspace-submit'
    Assert-Smoke ($started.jobs.Count -eq 1) 'Expected one job from the renamed checkout.'
    Wait-Job $started.jobs[0].id 'workspace'
    $reloaded = Send-Request @{action = 'workspace_jobs'; fingerprint = $preview.fingerprint} 'workspace-jobs'
    Assert-Smoke ($reloaded.jobs[0].id -eq $started.jobs[0].id) 'The workspace job could not be queried again.'

    $profile = @{repository = $fixture}
    foreach ($operation in 'setup','repair','update','verify') {
        $plan = Send-Request @{action = 'preview'; profile = $profile; operation = $operation; offline = $true} "$operation-plan"
        $expected = if ($operation -eq 'verify') { 'verify' } else { 'reuse' }
        Assert-Smoke ($plan.steps.Count -eq 1 -and $plan.steps[0].disposition -ceq $expected) "$operation did not retain the reviewed CMake."
        $job = Send-Request @{action = 'submit'; profile = $profile; operation = $operation; preview = $plan.fingerprint; offline = $true} "$operation-submit"
        Wait-Job $job.id $operation
    }

    # Replay an interrupted job journal in isolated storage. No live provider needs to be killed.
    Stop-Service
    $journal = Join-Path $state "jobs/$($job.id).json"
    $record = Get-Content -LiteralPath $journal -Raw | ConvertFrom-Json -AsHashtable -Depth 80
    $record.phase = 'running'
    $record | ConvertTo-Json -Depth 80 | Set-Content -LiteralPath $journal
    $interrupted = Send-Request @{action = 'job'; id = $job.id} 'restart-journal'
    Assert-Smoke ($interrupted.phase -ceq 'interrupted') 'Service restart did not mark the unfinished journal record as interrupted.'
    $recoverPlan = Send-Request @{action = 'preview'; profile = $profile; operation = 'verify'; offline = $true} 'recovery-plan'
    $retried = Send-Request @{action = 'recover'; id = $job.id; preview = $recoverPlan.fingerprint} 'recovery-submit'
    Assert-Smoke ($retried.id -gt $job.id) 'Recovery did not retain the original job.'
    Wait-Job $retried.id 'recovery'

    $cliVersion = Call-Smoke 'cli-managed-exec' $cnl @('tools','exec','--repository',$fixture,'--','cmake','--version')
    Assert-Smoke (($cliVersion -join ' ') -match [regex]::Escape($cmakeVersion)) 'CLI did not execute the resolved CMake.'
    $cliDigest = (Get-FileHash -LiteralPath $cnl).Hash.ToLowerInvariant()
    $cliDigest | Set-Content (Join-Path $Logs 'verified-cli-binary.sha256')
    if ($IsMacOS) {
        $apple = Send-Request @{action = 'resolve'; repository = $fixture; additional_tools = @('cxx')} 'apple-clang-resolution'
        $cxx = @($apple.tools | Where-Object tool -ceq 'cxx')
        Assert-Smoke (!$apple.missing.Count -and $cxx.Count -eq 1) 'Apple Clang resolution did not succeed.'
        $clang = Call-Smoke 'cli-managed-apple-clang' $cnl @('tools','exec','--repository',$fixture,'--tool','cxx','--','cxx','--version')
        Assert-Smoke (($clang -join ' ') -match 'Apple clang version') 'Managed execution did not invoke Apple Clang.'
        'NOT_RUN: CIRNET Testing macOS integration is deferred.' | Set-Content (Join-Path $Logs 'testing-platform.log')
        return
    }
    $resolved = Send-Request @{action = 'resolve'; repository = $Testing; revision = $env:TESTING_REVISION; verification = $true} 'testing-resolution'
    Assert-Smoke (!$resolved.missing.Count) "Testing requirements missing: $($resolved.missing.Keys -join ', ')"
    if ($IsWindows) {
        $compiler = @($resolved.tools | Where-Object tool -ceq 'msvc')
        $linker = @($resolved.tools | Where-Object tool -ceq 'msvc-link')
        Assert-Smoke ($compiler.Count -eq 1 -and $linker.Count -eq 1 -and
            $compiler[0].version -ceq $linker[0].version -and
            [IO.Path]::GetDirectoryName($compiler[0].executable) -ieq [IO.Path]::GetDirectoryName($linker[0].executable)) 'Testing requires a matching MSVC compiler and linker.'
    }
    $rustc = @($resolved.tools | Where-Object tool -ceq 'rustc')
    Assert-Smoke ($rustc.Count -eq 1) 'Expected one reviewed Rust compiler for Testing.'
    $engine = $rustc[0].executable -replace '^\\\\\?\\',''
    $allocation = Call-Smoke 'testing-storage' $pwsh @('-NoProfile','-NonInteractive','-File',
        (Join-Path $Testing 'scripts/continuity/storage.ps1'),'-Action','AllocateArtifacts','-Repository',$Testing,'-Purpose','verification') |
        ConvertFrom-Json -AsHashtable
    Assert-Smoke ($allocation.status -ceq 'PASS') "Testing storage: $($allocation['reason'])"
    foreach ($entry in $allocation.result.environment.GetEnumerator()) {
        [Environment]::SetEnvironmentVariable($entry.Key, $entry.Value)
    }
    $verify = @('-NoProfile','-NonInteractive','-File',(Join-Path $Testing 'scripts/run-verification.ps1'),
        '-Repository',$Testing,'-Revision',$env:TESTING_REVISION,'-Engine',$engine,
        '-StorageRoot',(Join-Path $allocation.result.directory 'verification/v1'))
    $review = Call-Smoke 'testing-preview' $pwsh ($verify + @('-Action','Preview')) '{"checkId":"rust-test"}' |
        ConvertFrom-Json -AsHashtable -Depth 80
    Assert-Smoke ($review.status -ceq 'PASS') 'Testing preview did not pass.'
    $inputJson = @{checkId = 'rust-test'; fingerprint = $review.result.fingerprint; authorized = $true;
        runId = [guid]::NewGuid().ToString('N')} | ConvertTo-Json -Compress
    $result = Call-Smoke 'testing-run' $pwsh ($verify + @('-Action','Run')) $inputJson |
        ConvertFrom-Json -AsHashtable -Depth 80
    Assert-Smoke ($result.status -ceq 'PASS') 'Managed Testing did not pass.'
} finally {
    $serviceLog = Join-Path $state 'service.log'
    if (Test-Path -LiteralPath $serviceLog) { Copy-Item -LiteralPath $serviceLog -Destination $Logs }
    if ($env:CIRNET_TOOLCHAINS_EXE -and $env:CIRNET_TOOLCHAINS_EXE.StartsWith($state)) {
        Stop-Service
    }
}
