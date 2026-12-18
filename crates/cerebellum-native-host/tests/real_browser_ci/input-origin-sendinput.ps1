param([Parameter(Mandatory)] [uint32] $BrowserProcessId)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or !$IsWindows) {
    throw 'Run this input control only on a disposable GitHub-hosted Windows runner.'
}

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

#pragma warning disable 0649 // The mouse variant only supplies the size of the native union.
public static class ProbeInput {
    [StructLayout(LayoutKind.Sequential)]
    struct KeyInput {
        public ushort VirtualKey, Scan;
        public uint Flags, Time;
        public UIntPtr Extra;
    }

    [StructLayout(LayoutKind.Sequential)]
    struct MouseInput {
        public int X, Y;
        public uint Data, Flags, Time;
        public UIntPtr Extra;
    }

    [StructLayout(LayoutKind.Explicit)]
    struct InputData {
        [FieldOffset(0)] public KeyInput Key;
        [FieldOffset(0)] public MouseInput Mouse;
    }

    [StructLayout(LayoutKind.Sequential)]
    struct Input {
        public uint Type;
        public InputData Data;
    }

    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr window, out uint pid);
    [DllImport("user32.dll")] static extern uint SendInput(uint count, Input[] inputs, int size);

    public static int SendA(uint browserPid) {
        // A fresh profile puts the owned Chrome window in the launch process.
        // Never send global input if a different process has the foreground.
        uint foregroundPid;
        IntPtr window = GetForegroundWindow();
        if (window == IntPtr.Zero || GetWindowThreadProcessId(window, out foregroundPid) == 0 || foregroundPid != browserPid)
            return -1;

        var down = new Input { Type = 1, Data = new InputData { Key = new KeyInput { VirtualKey = 0x41 } } };
        var up = down;
        up.Data.Key.Flags = 2;
        int size = Marshal.SizeOf(typeof(Input));
        uint sent = SendInput(2, new[] { down, up }, size);
        if (sent == 1) SendInput(1, new[] { up }, size);
        return (int)sent;
    }
}
'@

$sent = [ProbeInput]::SendA($BrowserProcessId)
if ($sent -eq -1) {
    @{ status = 'skipped'; reason = 'the probe Chrome process did not own the foreground window' } | ConvertTo-Json -Compress
} elseif ($sent -ne 2) {
    @{ status = 'skipped'; reason = 'SendInput did not accept the key pair'; acceptedEvents = $sent } | ConvertTo-Json -Compress
} else {
    @{ status = 'sent'; acceptedEvents = $sent } | ConvertTo-Json -Compress
}
