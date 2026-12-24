#requires -Version 7.4
param(
    [Parameter(Mandatory)][ValidateSet('Checks','Smoke')][string]$Stage,
    [Parameter(Mandatory)][string]$Logs
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Keep the runner SID, profile and working paths. Filter the token explicitly
# because hosted Windows images can have UAC disabled and no linked token.
Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Text;
using Microsoft.Win32.SafeHandles;

public static class CirnetStandardUser
{
    [StructLayout(LayoutKind.Sequential)]
    private struct StartupInfo
    {
        public int Size;
        public IntPtr Reserved, Desktop, Title;
        public int X, Y, Width, Height, Columns, Rows, Fill, Flags;
        public short ShowWindow, ReservedSize;
        public IntPtr ReservedBytes, Input, Output, Error;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct SidAndAttributes
    {
        public IntPtr Sid;
        public uint Attributes;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct ProcessInfo
    {
        public IntPtr Process, Thread;
        public int ProcessId, ThreadId;
    }

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool CreateRestrictedToken(
        SafeAccessTokenHandle token, uint flags, uint denyCount, ref SidAndAttributes deny,
        uint deleteCount, IntPtr delete, uint restrictCount, IntPtr restrict,
        out SafeAccessTokenHandle restricted);

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool GetTokenInformation(
        SafeAccessTokenHandle token, int kind, out int value, int size, out int written);

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool SetTokenInformation(
        SafeAccessTokenHandle token, int kind, ref IntPtr value, int size);

    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool CreateProcessAsUser(
        SafeAccessTokenHandle token, string application, StringBuilder commandLine,
        IntPtr processAttributes, IntPtr threadAttributes, bool inheritHandles,
        uint flags, IntPtr environment, string directory,
        ref StartupInfo startup, out ProcessInfo process);

    [DllImport("kernel32.dll")]
    private static extern IntPtr GetCurrentProcess();

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool DuplicateHandle(
        IntPtr sourceProcess, SafeFileHandle source, IntPtr targetProcess,
        out SafeFileHandle target, uint access, bool inherit, uint options);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern uint WaitForSingleObject(SafeFileHandle process, uint milliseconds);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetExitCodeProcess(SafeFileHandle process, out int exitCode);

    private static SafeFileHandle Inheritable(SafeFileHandle source)
    {
        const uint SameAccess = 2;
        IntPtr current = GetCurrentProcess();
        if (!DuplicateHandle(current, source, current, out var handle, 0, true, SameAccess))
            throw new Win32Exception(Marshal.GetLastWin32Error(), "Duplicate CI stdio handle");
        return handle;
    }

    public static bool IsElevated(SafeAccessTokenHandle token)
    {
        const int TokenElevation = 20;
        if (!GetTokenInformation(token, TokenElevation, out int elevated, sizeof(int), out _))
            throw new Win32Exception(Marshal.GetLastWin32Error(), "Query Windows token elevation");
        return elevated != 0;
    }

    private static void UseAccountAsDefaultOwner(SafeAccessTokenHandle token, SecurityIdentifier user)
    {
        // Git must recognize fixtures made in the restricted process as its own.
        const int TokenOwner = 4;
        var sid = new byte[user.BinaryLength];
        user.GetBinaryForm(sid, 0);
        var pinned = GCHandle.Alloc(sid, GCHandleType.Pinned);
        try
        {
            IntPtr owner = pinned.AddrOfPinnedObject();
            if (!SetTokenInformation(token, TokenOwner, ref owner, IntPtr.Size))
                throw new Win32Exception(Marshal.GetLastWin32Error(), "Set the CI token's default owner");
        }
        finally { pinned.Free(); }
    }

    public static int Run(
        string executable, string commandLine, string directory,
        SafeFileHandle stdin, SafeFileHandle stdout, SafeFileHandle stderr)
    {
        const uint DisableMaxPrivilege = 1, LuaToken = 4;
        using var identity = WindowsIdentity.GetCurrent();
        var administrators = new SecurityIdentifier(WellKnownSidType.BuiltinAdministratorsSid, null);
        var sid = new byte[administrators.BinaryLength];
        administrators.GetBinaryForm(sid, 0);
        var pinned = GCHandle.Alloc(sid, GCHandleType.Pinned);
        SafeAccessTokenHandle restricted;
        try
        {
            var deny = new SidAndAttributes { Sid = pinned.AddrOfPinnedObject() };
            if (!CreateRestrictedToken(identity.AccessToken, DisableMaxPrivilege | LuaToken,
                1, ref deny, 0, IntPtr.Zero, 0, IntPtr.Zero, out restricted))
                throw new Win32Exception(Marshal.GetLastWin32Error(), "Create restricted Windows CI token");
        }
        finally { pinned.Free(); }
        using (restricted)
        {
            if (IsElevated(restricted))
                throw new InvalidOperationException("Restricted Windows CI token is still elevated");

            UseAccountAsDefaultOwner(restricted, identity.User);
            using var input = Inheritable(stdin);
            using var output = Inheritable(stdout);
            using var error = Inheritable(stderr);
            const int UseStdHandles = 0x100;
            var startup = new StartupInfo {
                Size = Marshal.SizeOf<StartupInfo>(), Flags = UseStdHandles,
                Input = input.DangerousGetHandle(), Output = output.DangerousGetHandle(),
                Error = error.DangerousGetHandle()
            };
            const uint CreateNoWindow = 0x08000000;
            if (!CreateProcessAsUser(restricted, executable, new StringBuilder(commandLine),
                IntPtr.Zero, IntPtr.Zero, true, CreateNoWindow, IntPtr.Zero, directory, ref startup, out var child))
                throw new Win32Exception(Marshal.GetLastWin32Error(), "Start Windows CI with a standard user token");
            using var thread = new SafeFileHandle(child.Thread, true);
            using var process = new SafeFileHandle(child.Process, true);
            // GitHub Actions bounds the calling step and owns descendant cleanup.
            if (WaitForSingleObject(process, uint.MaxValue) != 0 ||
                !GetExitCodeProcess(process, out int exitCode))
                throw new Win32Exception(Marshal.GetLastWin32Error(), "Collect Windows CI exit code");
            return exitCode;
        }
    }
}
'@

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
$stdin = Join-Path $Logs 'standard-user.stdin'
[IO.File]::WriteAllBytes($stdin, [byte[]]@())
$inputFile = [IO.File]::OpenRead($stdin)
try {
    $outputFile = [IO.File]::Create($stdout)
    try {
        $errorFile = [IO.File]::Create($stderr)
        try {
            $command = '"{0}" -NoProfile -NonInteractive -File "{1}" -Stage {2} -StandardUser' -f $pwsh, $script, $Stage
            $exitCode = [CirnetStandardUser]::Run($pwsh, $command, (Get-Location).Path,
                $inputFile.SafeFileHandle, $outputFile.SafeFileHandle, $errorFile.SafeFileHandle)
        } finally { $errorFile.Dispose() }
    } finally { $outputFile.Dispose() }
} finally { $inputFile.Dispose() }
Get-Content -LiteralPath $stdout
Get-Content -LiteralPath $stderr
if ($exitCode -ne 0) { throw "Standard-user Windows $Stage stage exited with code $exitCode." }
