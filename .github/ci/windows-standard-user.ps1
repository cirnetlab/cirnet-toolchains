#requires -Version 7.4
param(
    [Parameter(Mandatory)][ValidateSet('Preflight','ExitProbe','Checks','Smoke')][string]$Stage,
    [Parameter(Mandatory)][string]$Logs
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Keep the runner SID, profile and working paths. Filter the token explicitly
# because hosted Windows images can have UAC disabled and no linked token.
if (!('CirnetStandardUser' -as [type])) {
    Add-Type -Path "$PSScriptRoot/WindowsStandardUser.cs"
}

if ($Stage -eq 'Smoke' -and $env:RUNNER_ENVIRONMENT -ceq 'github-hosted') {
    # Checkout ran before the restricted shell. Git rejects an Administrators-owned
    # worktree for a standard token, even when both processes use the same account.
    $owner = [Security.Principal.WindowsIdentity]::GetCurrent().User
    $administrators = [Security.Principal.SecurityIdentifier]::new('S-1-5-32-544')
    $testing = Join-Path (Get-Location).Path 'target/consumers/testing'
    foreach ($path in $testing,(Join-Path $testing '.git')) {
        $directory = Get-Item -LiteralPath $path
        if (!$directory.PSIsContainer -or ($directory.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw "Expected a local pinned Testing checkout directory at $path."
        }
        $acl = Get-Acl -LiteralPath $path
        if ($acl.GetOwner([Security.Principal.SecurityIdentifier]).Equals($administrators)) {
            $acl.SetOwner($owner)
            Set-Acl -LiteralPath $path -AclObject $acl
        }
    }
}

$pwsh = (Get-Process -Id $PID).Path
$script = Join-Path $PSScriptRoot 'verify.ps1'
$stdout = Join-Path $Logs "standard-user-$Stage.stdout.log"
$stderr = Join-Path $Logs "standard-user-$Stage.stderr.log"
$stdin = Join-Path $Logs "standard-user-$Stage.stdin"
[IO.File]::WriteAllBytes($stdin, [byte[]]@())
$inputFile = [IO.File]::OpenRead($stdin)
try {
    $outputFile = [IO.File]::Create($stdout)
    try {
        $errorFile = [IO.File]::Create($stderr)
        try {
            $nonce = [guid]::NewGuid().ToString('N')
            $principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
            $createStation = $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
            $station = if ($createStation) { "CirnetCI-$nonce" } else { [CirnetStandardUser]::CurrentStation() }
            $desktopName = if ($createStation) { 'Default' } else { "Verify-$nonce" }
            $desktopPath = "$station\$desktopName"
            $command = '"{0}" -NoProfile -NonInteractive -File "{1}" -Stage {2} -VerificationDesktop "{3}"' -f $pwsh, $script, $Stage, $desktopPath
            $timeout = if ($Stage -in 'Preflight','ExitProbe') { 45000 } else { 480000 }
            try {
                $exitCode = [CirnetStandardUser]::Run($pwsh, $command, (Get-Location).Path, $station, $desktopName,
                    $createStation, $timeout, $inputFile.SafeFileHandle, $outputFile.SafeFileHandle, $errorFile.SafeFileHandle)
            } catch {
                "Windows $Stage launch failed, parentAdministrator=$createStation, desktop=${desktopPath}. $($_.Exception.GetBaseException().Message)" |
                    Set-Content (Join-Path $Logs "standard-user-$Stage.launch.log")
                throw
            }
        } finally { $errorFile.Dispose() }
    } finally { $outputFile.Dispose() }
} finally { $inputFile.Dispose() }
Get-Content -LiteralPath $stdout
Get-Content -LiteralPath $stderr
$expectedExit = if ($Stage -eq 'ExitProbe') { 73 } else { 0 }
$hex = [BitConverter]::ToUInt32([BitConverter]::GetBytes([int]$exitCode), 0).ToString('X8')
$status = if ($hex -ceq 'C0000142') { ' STATUS_DLL_INIT_FAILED' } else { '' }
$tokenLog = Join-Path $Logs "windows-$Stage-token.log"
$childReady = (Test-Path -LiteralPath $tokenLog -PathType Leaf) -and
    ((Get-Content -LiteralPath $tokenLog) -ccontains "desktop=$desktopPath")
$report = "Windows $Stage pid launch: exit=$exitCode (0x$hex$status), childReady=$childReady, desktop=$desktopPath"
$report | Set-Content (Join-Path $Logs "standard-user-$Stage.launch.log")
if (!$childReady -or $exitCode -ne $expectedExit) {
    throw "$report. Expected a verified standard-user child and exit $expectedExit."
}
