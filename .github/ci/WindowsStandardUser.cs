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
    private struct ExtendedStartupInfo
    {
        public StartupInfo Startup;
        public IntPtr Attributes;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct SidAndAttributes
    {
        public IntPtr Sid;
        public uint Attributes;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct SecurityAttributes
    {
        public uint Size;
        public IntPtr Descriptor;
        public int Inherit;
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
        ref ExtendedStartupInfo startup, out ProcessInfo process);

    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool ConvertStringSecurityDescriptorToSecurityDescriptor(
        string sddl, uint revision, out IntPtr descriptor, IntPtr size);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr CreateWindowStation(
        string name, uint flags, uint access, ref SecurityAttributes attributes);

    [DllImport("user32.dll", SetLastError = true)]
    private static extern IntPtr GetProcessWindowStation();

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool SetProcessWindowStation(IntPtr station);

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool CloseWindowStation(IntPtr station);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr CreateDesktop(
        string name, IntPtr device, IntPtr mode, uint flags, uint access, ref SecurityAttributes attributes);

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool CloseDesktop(IntPtr desktop);

    [DllImport("user32.dll", SetLastError = true)]
    private static extern IntPtr GetThreadDesktop(uint threadId);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool GetUserObjectInformation(
        IntPtr handle, int index, StringBuilder name, uint bytes, out uint needed);

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool SetThreadDesktop(IntPtr desktop);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool InitializeProcThreadAttributeList(
        IntPtr list, uint count, uint flags, ref UIntPtr size);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool UpdateProcThreadAttribute(
        IntPtr list, uint flags, UIntPtr attribute, IntPtr value, UIntPtr size,
        IntPtr previousValue, IntPtr returnSize);

    [DllImport("kernel32.dll")]
    private static extern void DeleteProcThreadAttributeList(IntPtr list);

    [DllImport("kernel32.dll")]
    private static extern uint GetCurrentThreadId();

    [DllImport("kernel32.dll")]
    private static extern IntPtr LocalFree(IntPtr address);

    [DllImport("kernel32.dll")]
    private static extern IntPtr GetCurrentProcess();

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool TerminateProcess(SafeFileHandle process, uint exitCode);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool DuplicateHandle(
        IntPtr sourceProcess, SafeFileHandle source, IntPtr targetProcess,
        out SafeFileHandle target, uint access, bool inherit, uint options);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern uint WaitForSingleObject(SafeFileHandle process, uint milliseconds);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetExitCodeProcess(SafeFileHandle process, out int exitCode);

    private static Win32Exception Failure(string operation)
    {
        int code = Marshal.GetLastWin32Error();
        return new Win32Exception(code, $"{operation}: Win32 {code} (0x{code:X8}): {new Win32Exception(code).Message}");
    }

    private static string GetUserObjectName(IntPtr handle)
    {
        const int ObjectName = 2;
        var name = new StringBuilder(256);
        if (handle == IntPtr.Zero ||
            !GetUserObjectInformation(handle, ObjectName, name, (uint)name.Capacity * sizeof(char), out _))
            throw Failure("Read Windows station or desktop name");
        return name.ToString();
    }

    public static string CurrentStation() => GetUserObjectName(GetProcessWindowStation());

    public static string CurrentDesktop() =>
        CurrentStation() + "\\" + GetUserObjectName(GetThreadDesktop(GetCurrentThreadId()));

    private sealed class HandleList : IDisposable
    {
        public IntPtr Pointer { get; private set; }
        private IntPtr values;
        private bool initialized;

        public HandleList(params IntPtr[] handles)
        {
            UIntPtr size = UIntPtr.Zero;
            InitializeProcThreadAttributeList(IntPtr.Zero, 1, 0, ref size);
            if (size == UIntPtr.Zero)
                throw Failure("Size Windows CI handle allowlist");
            Pointer = Marshal.AllocHGlobal(checked((int)size.ToUInt64()));
            try
            {
                if (!InitializeProcThreadAttributeList(Pointer, 1, 0, ref size))
                    throw Failure("Initialize Windows CI handle allowlist");
                initialized = true;
                int bytes = handles.Length * IntPtr.Size;
                values = Marshal.AllocHGlobal(bytes);
                Marshal.Copy(handles, 0, values, handles.Length);
                const uint HandleListAttribute = 0x00020002;
                if (!UpdateProcThreadAttribute(Pointer, 0, (UIntPtr)HandleListAttribute,
                    values, (UIntPtr)bytes, IntPtr.Zero, IntPtr.Zero))
                    throw Failure("Set Windows CI handle allowlist");
            }
            catch
            {
                Dispose();
                throw;
            }
        }

        public void Dispose()
        {
            if (initialized) DeleteProcThreadAttributeList(Pointer);
            Marshal.FreeHGlobal(values);
            Marshal.FreeHGlobal(Pointer);
        }
    }

    private sealed class PrivateDesktop : IDisposable
    {
        private IntPtr station, desktop;

        public PrivateDesktop(string stationName, string desktopName, SecurityIdentifier user)
        {
            // Limit the new, noninteractive objects to the existing runner SID and SYSTEM.
            // The medium integrity label also permits the filtered token to use them.
            string sddl = $"D:P(A;;GA;;;{user.Value})(A;;GA;;;SY)S:(ML;;NW;;;ME)";
            if (!ConvertStringSecurityDescriptorToSecurityDescriptor(sddl, 1, out var descriptor, IntPtr.Zero))
                throw Failure("Compose private CI desktop ACL");
            try
            {
                var attributes = new SecurityAttributes {
                    Size = (uint)Marshal.SizeOf<SecurityAttributes>(), Descriptor = descriptor
                };
                const uint WindowStationAccess = 0x000F037F, DesktopAccess = 0x000F01FF;
                var original = GetProcessWindowStation();
                uint threadId = GetCurrentThreadId();
                var originalDesktop = GetThreadDesktop(threadId);
                if (original == IntPtr.Zero || originalDesktop == IntPtr.Zero)
                    throw Failure("Read parent window station and desktop");
                if (stationName != null)
                {
                    const uint CreateOnly = 1;
                    station = CreateWindowStation(stationName, CreateOnly, WindowStationAccess, ref attributes);
                    if (station == IntPtr.Zero)
                        throw Failure("Create private CI window station");
                    if (!SetProcessWindowStation(station))
                        throw Failure("Switch to private CI window station");
                }
                try
                {
                    desktop = CreateDesktop(desktopName, IntPtr.Zero, IntPtr.Zero, 0, DesktopAccess, ref attributes);
                    if (desktop == IntPtr.Zero)
                        throw Failure("Create private CI desktop");
                }
                finally
                {
                    if (station != IntPtr.Zero && !SetProcessWindowStation(original))
                        throw Failure("Restore parent window station");
                    if (GetThreadDesktop(threadId) != originalDesktop && !SetThreadDesktop(originalDesktop))
                        throw Failure("Restore parent desktop");
                }
            }
            catch
            {
                Dispose();
                throw;
            }
            finally { LocalFree(descriptor); }
        }

        public void Dispose()
        {
            if (desktop != IntPtr.Zero) CloseDesktop(desktop);
            if (station != IntPtr.Zero) CloseWindowStation(station);
        }
    }

    private static SafeFileHandle Inheritable(SafeFileHandle source)
    {
        const uint SameAccess = 2;
        IntPtr current = GetCurrentProcess();
        if (!DuplicateHandle(current, source, current, out var handle, 0, true, SameAccess))
            throw Failure("Duplicate CI stdio handle");
        return handle;
    }

    public static bool IsElevated(SafeAccessTokenHandle token)
    {
        const int TokenElevation = 20;
        if (!GetTokenInformation(token, TokenElevation, out int elevated, sizeof(int), out _))
            throw Failure("Query Windows token elevation");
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
                throw Failure("Set the CI token's default owner");
        }
        finally { pinned.Free(); }
    }

    public static int Run(
        string executable, string commandLine, string directory, string stationName, string desktopName, bool createStation, uint timeoutMs,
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
                throw Failure("Create restricted Windows CI token");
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
            using var desktop = new PrivateDesktop(createStation ? stationName : null, desktopName, identity.User);
            string desktopPath = stationName + "\\" + desktopName;
            IntPtr desktopPointer = Marshal.StringToHGlobalUni(desktopPath);
            try
            {
                const int UseStdHandles = 0x100;
                using var handles = new HandleList(input.DangerousGetHandle(),
                    output.DangerousGetHandle(), error.DangerousGetHandle());
                var startup = new ExtendedStartupInfo {
                    Startup = new StartupInfo {
                        Size = Marshal.SizeOf<ExtendedStartupInfo>(), Flags = UseStdHandles, Desktop = desktopPointer,
                        Input = input.DangerousGetHandle(), Output = output.DangerousGetHandle(),
                        Error = error.DangerousGetHandle()
                    },
                    Attributes = handles.Pointer
                };
                const uint CreateNoWindow = 0x08000000, ExtendedStartupInfoPresent = 0x00080000;
                if (!CreateProcessAsUser(restricted, executable, new StringBuilder(commandLine),
                    IntPtr.Zero, IntPtr.Zero, true, CreateNoWindow | ExtendedStartupInfoPresent,
                    IntPtr.Zero, directory, ref startup, out var child))
                    throw Failure("Start Windows CI on the private desktop");
                using var thread = new SafeFileHandle(child.Thread, true);
                using var process = new SafeFileHandle(child.Process, true);
                Console.WriteLine($"Windows CI pid={child.ProcessId}, desktop={desktopPath}, tokenElevated=false");
                uint wait = WaitForSingleObject(process, timeoutMs);
                if (wait == 258)
                {
                    if (!TerminateProcess(process, 1))
                        throw Failure("Terminate child after Windows CI launch timeout");
                    WaitForSingleObject(process, 5000);
                    throw new TimeoutException($"Windows CI child exceeded {timeoutMs} ms on {desktopPath}.");
                }
                if (wait != 0 || !GetExitCodeProcess(process, out int exitCode))
                    throw Failure("Collect Windows CI exit code");
                return exitCode;
            }
            finally { Marshal.FreeHGlobal(desktopPointer); }
        }
    }
}
