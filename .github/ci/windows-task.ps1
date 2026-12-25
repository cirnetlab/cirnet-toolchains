#requires -Version 7.4
param([Parameter(Mandatory)][ValidateSet('Preflight','Verify','Cleanup')][string]$Mode)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
if (!$IsWindows -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or $env:GITHUB_ACTIONS -cne 'true') {
    throw 'BLOCKED: the Windows account lifecycle requires an ephemeral GitHub-hosted runner.'
}
$principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if (!$principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'BLOCKED: the hosted Windows runner cannot provision a temporary local account and scheduled task.'
}

$source = (Resolve-Path "$PSScriptRoot/../..").Path
$lane = Join-Path $env:RUNNER_TEMP 'cirnet-ci-windows'
$logs = Join-Path $env:RUNNER_TEMP 'cirnet-ci-logs'
$record = Join-Path $env:RUNNER_TEMP 'cirnet-ci-windows-account.json'
$taskModes = 'Preflight','Verify'
New-Item -ItemType Directory -Force $logs | Out-Null

function Grant-Access([string]$Path, $Sid, [Security.AccessControl.FileSystemRights]$Rights) {
    $acl = Get-Acl -LiteralPath $Path
    $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
        $Sid, $Rights, 'ContainerInherit,ObjectInherit', 'None', 'Allow'))
    Set-Acl -LiteralPath $Path -AclObject $acl
}

function Copy-Tree([string]$From, [string]$To, [string[]]$Options = @()) {
    & "$env:SystemRoot/System32/robocopy.exe" $From $To /E /XJ /SL /COPY:DAT /DCOPY:DAT /R:1 /W:1 /NFL /NDL /NJH /NJS /NP @Options
    if ($LASTEXITCODE -ge 8) { throw "Robocopy exit $LASTEXITCODE copying $From to $To." }
    # Actions propagates the last native exit code. Robocopy uses 1–7 for successful copies with differences.
    $global:LASTEXITCODE = 0
}

function Copy-Logs {
    $childLogs = Join-Path $lane 'logs'
    if (!(Test-Path -LiteralPath $childLogs -PathType Container)) { return }
    foreach ($file in Get-ChildItem -LiteralPath $childLogs -File) {
        if (!($file.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            Copy-Item -LiteralPath $file.FullName -Destination $logs -Force
        }
    }
}

function Stop-Task([string]$Name) {
    $task = Get-ScheduledTask -TaskPath '\' -TaskName $Name -ErrorAction SilentlyContinue
    if ($null -eq $task) { return }
    if ($task.State -in 'Running','Queued') {
        Stop-ScheduledTask -InputObject $task
        $deadline = [DateTime]::UtcNow.AddSeconds(20)
        while ((Get-ScheduledTask -TaskPath '\' -TaskName $Name).State -in 'Running','Queued') {
            if ([DateTime]::UtcNow -ge $deadline) { throw "Scheduled task $Name did not stop." }
            Start-Sleep -Milliseconds 250
        }
    }
    Unregister-ScheduledTask -TaskPath '\' -TaskName $Name -Confirm:$false
    if (Get-ScheduledTask -TaskPath '\' -TaskName $Name -ErrorAction SilentlyContinue) {
        throw "Scheduled task $Name is still registered."
    }
}

function New-TemporaryPassword {
    ConvertTo-SecureString ([Convert]::ToHexString(
        [Security.Cryptography.RandomNumberGenerator]::GetBytes(32)) + '!Aa1') -AsPlainText -Force
}

function New-S4UTaskDefinition($Scheduler, [string]$UserId, [string]$Executable,
    [string]$Arguments, [string]$WorkingDirectory, [int]$Timeout) {
    $definition = $Scheduler.NewTask(0)
    $definition.Principal.UserId = $UserId
    $definition.Principal.LogonType = 2 # TASK_LOGON_S4U
    $definition.Principal.RunLevel = 0 # TASK_RUNLEVEL_LUA
    $definition.Settings.ExecutionTimeLimit = [Xml.XmlConvert]::ToString([TimeSpan]::FromSeconds($Timeout))
    $definition.Settings.MultipleInstances = 2 # TASK_INSTANCES_IGNORE_NEW
    $action = $definition.Actions.Create(0) # TASK_ACTION_EXEC
    $action.Path = $Executable
    $action.Arguments = $Arguments
    $action.WorkingDirectory = $WorkingDirectory
    $definition
}

function Register-S4UTask([string]$Name, $Account, [string]$Executable, [string]$Arguments,
    [string]$WorkingDirectory, [int]$Timeout) {
    $scheduler = New-Object -ComObject Schedule.Service
    $scheduler.Connect()
    $folder = $scheduler.GetFolder('\')
    $userId = "$env:COMPUTERNAME\$($Account.Name)"
    $definition = New-S4UTaskDefinition $scheduler $userId $Executable $Arguments $WorkingDirectory $Timeout
    # Cross-user S4U registration requires the target account's password.
    # Rotate it in memory for each step. S4U does not save it with the task.
    $password = New-TemporaryPassword
    try {
        Set-LocalUser -SID ([Security.Principal.SecurityIdentifier]::new($Account.Sid)) -Password $password
        $credential = [pscredential]::new($userId, $password)
        $null = $folder.RegisterTaskDefinition($Name, $definition, 2, $userId,
            $credential.GetNetworkCredential().Password, 2, $null) # TASK_CREATE, TASK_LOGON_S4U
    } finally {
        $password.Dispose()
    }
}

function Test-ChildToken($Account, [string]$TaskMode) {
    $tokenPath = Join-Path $lane "logs/$TaskMode-token.json"
    if (!(Test-Path -LiteralPath $tokenPath -PathType Leaf)) { return $false }
    $token = Get-Content -LiteralPath $tokenPath -Raw | ConvertFrom-Json -AsHashtable
    $logonMatches = switch ($Account.Logon) {
        'S4U' { $token.batch -and !$token.interactive }
        'Local' { $token.interactive -and !$token.batch }
        default { $false }
    }
    return $logonMatches -and $token.sid -ceq $Account.Sid -and $token.administrator -eq $false -and
        $token.working_directory -ieq (Join-Path $lane 'work') -and $token.process_architecture -ceq 'X64'
}

function Write-LaunchEvents([string]$Name, [datetime]$Since, [string]$Log) {
    # LastTaskResult can remain SCHED_S_TASK_HAS_NOT_RUN even on a launch failure.
    try {
        $filter = @{LogName='Microsoft-Windows-TaskScheduler/Operational'; StartTime=$Since}
        $events = Get-WinEvent -FilterHashtable $filter -ErrorAction Stop
        foreach ($event in $events) {
            $xml = [xml]$event.ToXml()
            $data = @{}
            foreach ($field in $xml.SelectNodes('//*[local-name()="Data"]')) {
                $data[$field.GetAttribute('Name')] = $field.InnerText
            }
            if ($data['TaskName'] -eq "\$Name") {
                "TaskScheduler event=$($event.Id) result=$($data['ResultCode']) error=$($data['ErrorValue'])" |
                    Tee-Object -FilePath $Log -Append | Out-Host
            }
        }
    } catch {
        "Scheduler events unavailable: $($_.Exception.Message)" | Add-Content -LiteralPath $Log
    }
}

function Invoke-ScheduledTaskRun($Account, [string]$TaskMode, [int]$Timeout, [uint32]$ExpectedExit,
    [string]$Executable, [string]$TaskArgs) {
    $name = "$($Account.Name)-$TaskMode"
    $phase = 'register'
    $since = Get-Date
    $log = Join-Path $logs "$TaskMode-scheduler.log"
    try {
        Register-S4UTask $name $Account $Executable "$TaskArgs -Logon S4U" (Join-Path $lane 'work') $Timeout
        $task = Get-ScheduledTask -TaskPath '\' -TaskName $name
        $phase = 'verify registration'
        if ($task.Principal.LogonType -ne 'S4U' -or $task.Principal.RunLevel -ne 'Limited') {
            throw 'Task Scheduler did not retain the required S4U/Limited principal.'
        }
        $baseline = (Get-ScheduledTaskInfo -TaskPath '\' -TaskName $name).LastRunTime
        $phase = 'start'
        Start-ScheduledTask -TaskPath '\' -TaskName $name
        $phase = 'wait'
        $deadline = [DateTime]::UtcNow.AddSeconds($Timeout + 5)
        $started = $false
        do {
            Start-Sleep -Milliseconds 400
            $info = Get-ScheduledTaskInfo -TaskPath '\' -TaskName $name
            $state = (Get-ScheduledTask -TaskPath '\' -TaskName $name).State
            if ($state -eq 'Running' -or $info.LastRunTime -ne $baseline -or $info.LastTaskResult -ne 0x41303) {
                $started = $true
            }
            if ($state -notin 'Running','Queued' -and $info.LastRunTime -ne $baseline -and
                $info.LastTaskResult -ne 0x00041301) { break }
        } while ([DateTime]::UtcNow -lt $deadline)
        $phase = 'check exit'
        $exit = [uint32]([long]$info.LastTaskResult -band 0xffffffffL)
        $ready = Test-ChildToken $Account $TaskMode
        $summary = "S4U/Limited $TaskMode state=$state, LastRunTime=$($info.LastRunTime), result=0x$($exit.ToString('X8')), childReady=$ready, expected=$ExpectedExit."
        $summary | Set-Content $log
        Write-Host $summary
        if ($info.LastRunTime -eq $baseline -or $state -in 'Running','Queued' -or !$ready -or $exit -ne $ExpectedExit) {
            Write-LaunchEvents $name $since $log
            if ($TaskMode -eq 'Preflight' -and !$started -and $state -eq 'Ready' -and $exit -eq 0x41303) {
                return $false
            }
            $reason = switch ($exit.ToString('X8')) {
                '00041303' { 'Task Scheduler never started the action (SCHED_S_TASK_HAS_NOT_RUN).' }
                '80070569' { 'The temporary account was denied the batch logon type (ERROR_LOGON_TYPE_NOT_GRANTED).' }
                '8007052E' { 'Windows rejected S4U logon for the temporary local account (ERROR_LOGON_FAILURE).' }
                default { 'Inspect the scheduler result and the child token/transcript logs.' }
            }
            throw "$summary $reason"
        }
        return $true
    } catch {
        $details = $_.Exception.GetBaseException()
        $gate = if ($TaskMode -eq 'Preflight') { 'BLOCKED' } else { 'FAIL' }
        $message = "$gate - Task Scheduler S4U/Limited $TaskMode at $phase (HRESULT 0x$($details.HResult.ToString('X8'))). $($details.Message)"
        $message | Add-Content (Join-Path $logs "$TaskMode-scheduler.log")
        throw $message
    } finally {
        try { Stop-Task $name } finally { Copy-Logs }
    }
}

function Invoke-LimitedTask($Account, [string]$TaskMode, [int]$Timeout, [uint32]$ExpectedExit) {
    $pwsh = (Get-Process -Id $PID).Path
    $runner = Join-Path $lane 'windows-task-child.ps1'
    $taskArgs = '-NoProfile -NonInteractive -File "{0}" -Mode {1} -Root "{2}" -Sid {3}' -f $runner,$TaskMode,$lane,$Account.Sid
    if ($Account.Logon -eq 'S4U') {
        if (Invoke-ScheduledTaskRun $Account $TaskMode $Timeout $ExpectedExit $pwsh $taskArgs) { return }
        # The never-run task has been unregistered. Never retry an initialized child or verification.
        if ($TaskMode -ne 'Preflight' -or (Get-ChildItem -LiteralPath (Join-Path $lane 'logs') -Force)) {
            throw 'BLOCKED: unexpected child evidence after SCHED_S_TASK_HAS_NOT_RUN.'
        }
        Write-Warning 'S4U preflight never ran (0x00041303). Probing local logon with the same standard account.'
        $Account.Logon = 'Local'
    }
    if ($Account.Logon -cne 'Local') { throw 'Invalid Windows CI logon mechanism.' }
    $log = Join-Path $logs "$TaskMode-local.log"
    $password = New-TemporaryPassword
    $child = $null
    try {
        Set-LocalUser -SID ([Security.Principal.SecurityIdentifier]::new($Account.Sid)) -Password $password
        $credential = [pscredential]::new("$env:COMPUTERNAME\$($Account.Name)", $password)
        $child = Start-Process -FilePath $pwsh -ArgumentList "$taskArgs -Logon Local" -Credential $credential `
            -LoadUserProfile -UseNewEnvironment -WorkingDirectory (Join-Path $lane 'work') -WindowStyle Hidden -PassThru
        if (!$child.WaitForExit($Timeout * 1000)) {
            $child.Kill($true)
            throw "Local $TaskMode timed out after $Timeout seconds."
        }
        $ready = Test-ChildToken $Account $TaskMode
        $summary = "Local $TaskMode exit=$($child.ExitCode), childReady=$ready, expected=$ExpectedExit."
        $summary | Set-Content $log
        Write-Host $summary
        if (!$ready -or $child.ExitCode -ne $ExpectedExit) { throw $summary }
    } catch {
        $details = $_.Exception.GetBaseException()
        $gate = if ($TaskMode -eq 'Preflight') { 'BLOCKED' } else { 'FAIL' }
        $code = if ($details -is [ComponentModel.Win32Exception]) { "Win32 $($details.NativeErrorCode)" }
            else { "HRESULT 0x$($details.HResult.ToString('X8'))" }
        $message = "$gate - Windows local logon $TaskMode ($code). $($details.Message)"
        $message | Add-Content $log
        throw $message
    } finally {
        $password.Dispose()
        if ($child) { $child.Dispose() }
        Copy-Logs
    }
}

if ($Mode -eq 'Preflight') {
    if ((Get-Service -Name Schedule).Status -ne 'Running') { throw 'BLOCKED: Windows Task Scheduler service is unavailable.' }
    if ((Test-Path -LiteralPath $record) -or (Test-Path -LiteralPath $lane)) { throw 'BLOCKED: Windows CI task state already exists.' }
    $name = 'CnlCi' + [guid]::NewGuid().ToString('N').Substring(0,14)
    $account = @{Name=$name; Sid=''; Logon='S4U'; PreflightPassed=$false}
    $account | ConvertTo-Json | Set-Content -LiteralPath $record
    $password = New-TemporaryPassword
    try {
        $user = New-LocalUser -Name $name -Password $password -Description "CIRNET CI ephemeral $name"
    } finally { $password.Dispose() }
    $account.Sid = $user.SID.Value
    $account | ConvertTo-Json | Set-Content -LiteralPath $record
    $users = [Security.Principal.SecurityIdentifier]::new('S-1-5-32-545')
    if ($user.SID.Value -notin (Get-LocalGroupMember -SID $users | ForEach-Object { $_.SID.Value })) {
        Add-LocalGroupMember -SID $users -Member $user
    }
    New-Item -ItemType Directory -Path $lane | Out-Null
    $acl = Get-Acl -LiteralPath $lane
    $acl.SetAccessRuleProtection($true, $false)
    foreach ($trustedSid in [Security.Principal.WindowsIdentity]::GetCurrent().User,
        [Security.Principal.SecurityIdentifier]::new('S-1-5-18'),
        [Security.Principal.SecurityIdentifier]::new('S-1-5-32-544')) {
        $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
            $trustedSid, 'FullControl', 'ContainerInherit,ObjectInherit', 'None', 'Allow'))
    }
    Set-Acl -LiteralPath $lane -AclObject $acl
    Grant-Access $lane $user.SID ReadAndExecute
    foreach ($dir in 'work','logs','profile','tmp','cargo','rustup','target','scratch') {
        $path = Join-Path $lane $dir
        New-Item -ItemType Directory -Path $path | Out-Null
        if ($dir -ne 'work') { Grant-Access $path $user.SID Modify }
    }
    Copy-Item -LiteralPath "$PSScriptRoot/windows-task-child.ps1" -Destination $lane
    @{
        toolPaths = @('git','cmake' | ForEach-Object {
            Split-Path -Parent (Get-Command $_ -CommandType Application | Select-Object -First 1).Path
        } | Select-Object -Unique)
    } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $lane 'inputs.json')
    Invoke-LimitedTask $account Preflight 45 73
    $account.PreflightPassed = $true
    $account | ConvertTo-Json | Set-Content -LiteralPath $record
    return
}

if (!(Test-Path -LiteralPath $record -PathType Leaf)) {
    if ($Mode -eq 'Cleanup') { return }
    throw 'Windows CI requires successful preflight.'
}
$account = Get-Content -LiteralPath $record -Raw | ConvertFrom-Json -AsHashtable
if ($account.Name -cnotmatch '^CnlCi[0-9a-f]{14}$' -or ($account.Sid -and $account.Sid -cnotmatch '^S-1-5-21-(\d+-){3}\d+$')) {
    throw 'Invalid temporary Windows CI account record.'
}
$user = Get-LocalUser -Name $account.Name -ErrorAction SilentlyContinue
if ($user -and ($user.Description -cne "CIRNET CI ephemeral $($account.Name)" -or ($account.Sid -and $user.SID.Value -cne $account.Sid))) {
    throw 'The temporary Windows CI account identity changed.'
}

if ($Mode -eq 'Cleanup') {
    $errors = [Collections.Generic.List[string]]::new()
    foreach ($taskMode in $taskModes) {
        try { Stop-Task "$($account.Name)-$taskMode" } catch { $errors.Add($_.Exception.Message) }
    }
    $sid = if ($user) { $user.SID.Value } else { $account.Sid }
    if ($user) {
        try {
            Disable-LocalUser -SID $user.SID
        } catch { $errors.Add($_.Exception.Message) }
        try {
            Get-Process -IncludeUserName -ErrorAction SilentlyContinue | Where-Object UserName -IEQ "$env:COMPUTERNAME\$($account.Name)" |
                Stop-Process -Force
        } catch { $errors.Add($_.Exception.Message) }
        try {
            Remove-LocalUser -SID $user.SID
            if (Get-LocalUser -Name $account.Name -ErrorAction SilentlyContinue) { throw 'Temporary account remains registered.' }
        } catch { $errors.Add($_.Exception.Message) }
    }
    if ($sid) {
        try {
            $deadline = [DateTime]::UtcNow.AddSeconds(30)
            do {
                $profile = Get-CimInstance Win32_UserProfile -Filter "SID='$sid'"
                if (!$profile -or !$profile.Loaded) { break }
                Start-Sleep -Seconds 1
            } while ([DateTime]::UtcNow -lt $deadline)
            if ($profile) {
                if ($profile.Loaded -or $profile.Special) { throw "Temporary profile $sid is still loaded or marked special." }
                Remove-CimInstance -InputObject $profile
                if (Get-CimInstance Win32_UserProfile -Filter "SID='$sid'") { throw 'Temporary profile remains registered.' }
            }
        } catch { $errors.Add($_.Exception.Message) }
    }
    if ($errors.Count) {
        $errors | Set-Content (Join-Path $logs 'windows-cleanup.log')
        throw "Windows CI cleanup failed. $($errors -join ' ')"
    }
    Remove-Item -LiteralPath $record
    'Temporary scheduled tasks, account and any Windows profile removed.' |
        Set-Content (Join-Path $logs 'windows-cleanup.log')
    return
}

if (!$user -or !$account.Sid -or !$account.PreflightPassed) {
    throw 'Windows CI requires successful standard-user preflight.'
}
$settingsPath = Join-Path $lane 'inputs.json'
$settings = Get-Content -LiteralPath $settingsPath -Raw | ConvertFrom-Json -AsHashtable
$settings.rustVersion = [regex]::Match((Get-Content (Join-Path $source 'rust-toolchain.toml') -Raw),
    '(?m)^channel = "([0-9.]+)"\r?$').Groups[1].Value
if (!$settings.rustVersion) { throw 'Could not read the pinned Rust release.' }
$settings.target = $env:CI_TARGET
$settings.revision = $env:CIRNET_TOOLCHAINS_BUILD_REVISION
$settings.cliRevision = $env:CLI_REVISION
$settings.testingRevision = $env:TESTING_REVISION
$settings.sourceDateEpoch = $env:SOURCE_DATE_EPOCH
$settings | ConvertTo-Json | Set-Content -LiteralPath $settingsPath

$paths = [ordered]@{source=$source; cli=(Join-Path $source 'target/consumers/cli'); testing=(Join-Path $source 'target/consumers/testing')}
foreach ($key in $paths.Keys) {
    $destination = Join-Path $lane "work/$key"
    Copy-Tree $paths[$key] $destination @('/XD',(Join-Path $paths[$key] 'target'))
    foreach ($directory in $destination,(Join-Path $destination '.git')) {
        & "$env:SystemRoot/System32/icacls.exe" $directory /setowner "*$($account.Sid)" /Q
        if ($LASTEXITCODE -ne 0) { throw "Could not assign ownership of the staged Git directory $directory." }
    }
}
$shim = (Get-Command rustup -CommandType Application | Select-Object -First 1).Path
$shimHome = New-Item -ItemType Directory -Force (Join-Path $lane 'cargo/bin')
foreach ($name in 'rustup','cargo','rustc','rustfmt','cargo-fmt','cargo-clippy','clippy-driver') {
    Copy-Item -LiteralPath $shim -Destination (Join-Path $shimHome.FullName "$name.exe")
}
$hostRustup = & $shim show home
if ($LASTEXITCODE -ne 0) { throw 'Could not locate the host Rustup home.' }
$toolchain = "$($settings.rustVersion)-$($settings.target)"
Copy-Tree (Join-Path $hostRustup "toolchains/$toolchain") (Join-Path $lane "rustup/toolchains/$toolchain")
$hostCargo = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
foreach ($dir in 'registry/index','registry/cache','git/db') {
    $cached = Join-Path $hostCargo $dir
    if (Test-Path -LiteralPath $cached -PathType Container) { Copy-Tree $cached (Join-Path $lane "cargo/$dir") }
}
$hostTarget = $env:CARGO_TARGET_DIR
foreach ($dir in 'debug','release') {
    $cached = Join-Path $hostTarget $dir
    if (Test-Path -LiteralPath $cached -PathType Container) { Copy-Tree $cached (Join-Path $lane "target/$dir") }
}

Invoke-LimitedTask $account Verify 900 0
foreach ($dir in 'debug','release') {
    Copy-Tree (Join-Path $lane "target/$dir") (Join-Path $hostTarget $dir)
}
$environment = Get-Content -LiteralPath (Join-Path $logs 'environment.json') -Raw | ConvertFrom-Json -AsHashtable
$environment.windows_standard_user = Get-Content -LiteralPath (Join-Path $logs 'Verify-token.json') -Raw | ConvertFrom-Json -AsHashtable
$environment.windows_offline_environment = Get-Content -LiteralPath (Join-Path $logs 'Verify-environment.json') -Raw | ConvertFrom-Json -AsHashtable
$environment | ConvertTo-Json -Depth 8 | Set-Content (Join-Path $logs 'environment.json')
