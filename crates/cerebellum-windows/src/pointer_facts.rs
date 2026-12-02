//! Cursor and window-manager readings for the physical desktop.

use std::{io, mem::size_of};
use windows_sys::Win32::{
    Foundation::POINT,
    Graphics::Gdi::{
        EnumDisplayDevicesW, EnumDisplaySettingsW, DEVMODEW, DISPLAY_DEVICEW,
        DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DM_PELSHEIGHT, DM_PELSWIDTH, DM_POSITION,
        ENUM_CURRENT_SETTINGS,
    },
    UI::WindowsAndMessaging::{
        GetCursorPos, GetGUIThreadInfo, GetPhysicalCursorPos, GetSystemMetrics,
        SystemParametersInfoW, WindowFromPoint, GUITHREADINFO, SM_CXVIRTUALSCREEN,
        SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SPI_GETMOUSEWHEELROUTING,
    },
};

pub fn cursor_position() -> io::Result<(i32, i32)> {
    let mut point = POINT::default();
    // SAFETY: GetCursorPos writes one initialized POINT through the supplied pointer.
    if unsafe { GetCursorPos(&mut point) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((point.x, point.y))
}

pub fn physical_cursor_position() -> io::Result<(i32, i32)> {
    let mut point = POINT::default();
    // SAFETY: GetPhysicalCursorPos writes a POINT to the initialized buffer.
    if unsafe { GetPhysicalCursorPos(&mut point) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((point.x, point.y))
}

pub fn window_at_point((x, y): (i32, i32)) -> Option<u32> {
    // SAFETY: WindowFromPoint takes a POINT by value and returns a borrowed HWND.
    let hwnd = unsafe { WindowFromPoint(POINT { x, y }) };
    (!hwnd.is_null()).then_some(hwnd as usize as u32)
}

pub fn gui_thread_capture(tid: u32) -> io::Result<Option<u32>> {
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: The initialized structure has the required size. A zero tid reads the
    // foreground thread, as documented by GetGUIThreadInfo.
    if unsafe { GetGUIThreadInfo(tid, &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((!info.hwndCapture.is_null()).then_some(info.hwndCapture as usize as u32))
}

pub fn mouse_wheel_routing() -> io::Result<u32> {
    let mut routing = 0_u32;
    // SAFETY: SPI_GETMOUSEWHEELROUTING writes a UINT to pvParam.
    if unsafe {
        SystemParametersInfoW(
            SPI_GETMOUSEWHEELROUTING,
            0,
            (&mut routing as *mut u32).cast(),
            0,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(routing)
}

pub fn virtual_screen() -> [i32; 4] {
    // SAFETY: Each metric reading takes a constant and returns an integer.
    unsafe {
        [
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        ]
    }
}

/// A display's current mode in physical pixels. `EnumDisplaySettingsW`
/// does not participate in DPI virtualization.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct PhysicalDisplayMode {
    pub device: [u16; 32],
    pub origin: (i32, i32),
    pub size: (u32, u32),
}

pub fn physical_display_modes() -> io::Result<Vec<PhysicalDisplayMode>> {
    let mut modes = Vec::new();
    for index in 0.. {
        let mut device = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        // SAFETY: Null enumerates display adapters; the initialized device is writable.
        if unsafe { EnumDisplayDevicesW(std::ptr::null(), index, &mut device, 0) } == 0 {
            break;
        }
        if device.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP == 0 {
            continue;
        }
        let mut mode = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        // SAFETY: DeviceName is the null-terminated name returned by EnumDisplayDevicesW.
        // The mode is writable, its size is set and no driver-private bytes were requested.
        if unsafe {
            EnumDisplaySettingsW(device.DeviceName.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let fields = DM_POSITION | DM_PELSWIDTH | DM_PELSHEIGHT;
        if mode.dmFields & fields != fields {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "display mode incomplete",
            ));
        }
        // SAFETY: DM_POSITION identifies the display variant of the union.
        let point = unsafe { mode.Anonymous1.Anonymous2.dmPosition };
        modes.push(PhysicalDisplayMode {
            device: device.DeviceName,
            origin: (point.x, point.y),
            size: (mode.dmPelsWidth, mode.dmPelsHeight),
        });
    }
    Ok(modes)
}
