param([Parameter(Mandatory)] [uint32] $BrowserProcessId)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or !$IsWindows) {
    throw 'Run this input control only on a disposable GitHub-hosted Windows runner.'
}

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Threading;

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
    [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr window);
    [DllImport("user32.dll")] static extern bool IsIconic(IntPtr window);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll")] static extern bool ShowWindow(IntPtr window, int command);
    delegate bool WindowVisitor(IntPtr window, IntPtr data);
    [DllImport("user32.dll")] static extern bool EnumWindows(WindowVisitor visit, IntPtr data);
    [DllImport("user32.dll", SetLastError = true)] static extern uint SendInput(uint count, Input[] inputs, int size);

    public static uint ForegroundProcess() {
        uint pid = 0;
        IntPtr window = GetForegroundWindow();
        if (window != IntPtr.Zero) GetWindowThreadProcessId(window, out pid);
        return pid;
    }

    public static string TryForeground(uint browserPid) {
        if (ForegroundProcess() == browserPid) return "already foreground";
        IntPtr owned = IntPtr.Zero;
        EnumWindows((window, data) => {
            uint owner;
            GetWindowThreadProcessId(window, out owner);
            if (owner != browserPid || !IsWindowVisible(window)) return true;
            owned = window;
            return false;
        }, IntPtr.Zero);
        if (owned == IntPtr.Zero) return "no visible window in the launch process on this desktop";
        if (IsIconic(owned)) ShowWindow(owned, 9); // SW_RESTORE
        bool accepted = SetForegroundWindow(owned);
        for (int attempt = 0; attempt < 20; ++attempt) {
            if (ForegroundProcess() == browserPid) return "foreground acquired";
            Thread.Sleep(50);
        }
        return accepted ? "foreground request did not reach Chrome on this desktop" : "SetForegroundWindow was refused";
    }

    public static int SendA(uint browserPid) {
        // A fresh profile puts the owned Chrome window in the launch process.
        // Never send global input if a different process has the foreground.
        if (ForegroundProcess() != browserPid) return -1;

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

$foreground = [ProbeInput]::TryForeground($BrowserProcessId)
$sent = [ProbeInput]::SendA($BrowserProcessId)
if ($sent -eq -1) {
    @{ status = 'skipped'; reason = $foreground; browserProcessId = $BrowserProcessId; foregroundProcessId = [ProbeInput]::ForegroundProcess() } | ConvertTo-Json -Compress
} elseif ($sent -ne 2) {
    @{ status = 'skipped'; reason = 'SendInput did not accept the key pair'; foreground = $foreground; acceptedEvents = $sent } | ConvertTo-Json -Compress
} else {
    @{ status = 'sent'; foreground = $foreground; acceptedEvents = $sent } | ConvertTo-Json -Compress
}
