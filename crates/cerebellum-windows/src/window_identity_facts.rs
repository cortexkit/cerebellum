use std::io;
use std::path::PathBuf;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM},
    System::SystemInformation::GetSystemDirectoryW,
    UI::WindowsAndMessaging::{
        EnumChildWindows, EnumWindows, GetAncestor, GetClassNameW, GetWindowTextW,
        GetWindowThreadProcessId, IsWindowVisible, GA_PARENT,
    },
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WindowIdentityFacts {
    pub number: u32,
    pub pid: u32,
    pub tid: u32,
    pub class: String,
    pub title: String,
    pub visible_style: bool,
}

pub struct WindowRoutingFacts {
    pub number: u32,
    pub pid: u32,
    pub tid: u32,
    pub class: String,
}

unsafe extern "system" fn window_number(hwnd: HWND, data: LPARAM) -> i32 {
    // The enumeration functions invoke this callback synchronously with a
    // pointer to the caller's live vector.
    unsafe { &mut *(data as *mut Vec<u32>) }.push(hwnd as usize as u32);
    1
}

pub fn desktop_window_numbers() -> io::Result<Vec<u32>> {
    let mut windows = Vec::new();
    // This stack pointer lives until enumeration returns.
    if unsafe {
        EnumWindows(
            Some(window_number),
            (&mut windows as *mut Vec<u32>) as LPARAM,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(windows)
}

pub fn child_window_numbers(parent: u32) -> Vec<u32> {
    let mut windows = Vec::new();
    // The handle is a Win32 HWND value. A missing root is detected by a
    // separate owner reading; EnumChildWindows does not report that error.
    unsafe {
        EnumChildWindows(
            parent as usize as HWND,
            Some(window_number),
            (&mut windows as *mut Vec<u32>) as LPARAM,
        )
    };
    windows
}

pub fn window_identity_facts(number: u32) -> io::Result<WindowIdentityFacts> {
    let (routing, (title, visible_style)) = read_window_facts(number, |hwnd| {
        let mut title = [0; 1024];
        // The title buffer is writable and its length includes the terminator.
        let len = unsafe { GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32) }.max(0);
        let visible_style = unsafe { IsWindowVisible(hwnd) } != 0;
        (
            String::from_utf16_lossy(&title[..len as usize]),
            visible_style,
        )
    })?;
    Ok(WindowIdentityFacts {
        number: routing.number,
        pid: routing.pid,
        tid: routing.tid,
        class: routing.class,
        title,
        visible_style,
    })
}

/// Read the route to a window without reading its caption or content.
pub fn window_routing_facts(number: u32) -> io::Result<WindowRoutingFacts> {
    read_window_facts(number, |_| ()).map(|(routing, ())| routing)
}

/// The classes of the windows that Windows opens for a console program. Each one
/// counts as a window of the program that runs in it. The second one is never
/// seen: it stands in for the first while Windows Terminal shows the program.
const CONSOLE_CLASSES: [&str; 2] = ["ConsoleWindowClass", "PseudoConsoleWindow"];

/// Whether one of the process's windows is a console window.
pub fn has_console_window(pid: u32) -> io::Result<bool> {
    // A window that closes during the search is passed over.
    Ok(desktop_window_numbers()?.into_iter().any(|window| {
        window_routing_facts(window)
            .is_ok_and(|facts| facts.pid == pid && CONSOLE_CLASSES.contains(&facts.class.as_str()))
    }))
}

fn read_window_facts<T>(
    number: u32,
    read_extra: impl FnOnce(HWND) -> T,
) -> io::Result<(WindowRoutingFacts, T)> {
    let hwnd = number as usize as HWND;
    let mut pid = 0;
    // The output is a writable process ID. Invalid HWNDs return zero.
    let tid = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if tid == 0 || pid == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut class = [0; 257];
    // The class buffer is writable and its length includes the terminator.
    let class_len = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
    if class_len == 0 {
        return Err(io::Error::last_os_error());
    }
    let extra = read_extra(hwnd);
    let mut now_pid = 0;
    if unsafe { GetWindowThreadProcessId(hwnd, &mut now_pid) } != tid || pid != now_pid {
        return Err(io::Error::other("window owner changed"));
    }
    Ok((
        WindowRoutingFacts {
            number,
            pid,
            tid,
            class: String::from_utf16(&class[..class_len as usize])
                .map_err(|_| io::ErrorKind::InvalidData)?,
        },
        extra,
    ))
}

/// A direct child window's owner and class. Titles are not read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChildWindowOwner {
    pub number: u32,
    pub pid: u32,
    pub tid: u32,
    pub class: String,
}

/// Read the owner and class of each direct child of `parent`. A child whose
/// parent or owner changes during the reading is an error, not omitted.
pub fn direct_child_window_owners(parent: u32) -> io::Result<Vec<ChildWindowOwner>> {
    let parent_hwnd = parent as usize as HWND;
    let mut children = Vec::new();
    for number in child_window_numbers(parent) {
        let hwnd = number as usize as HWND;
        // GetAncestor reads the window's current parent; enumeration also
        // returns deeper descendants, which are skipped here.
        if unsafe { GetAncestor(hwnd, GA_PARENT) } != parent_hwnd {
            continue;
        }
        let mut pid = 0;
        // The output is a writable process ID. Invalid HWNDs return zero.
        let tid = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if tid == 0 || pid == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut class = [0; 257];
        // A writable UTF-16 buffer with an explicit length.
        let class_len = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
        if class_len == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut now_pid = 0;
        if unsafe { GetWindowThreadProcessId(hwnd, &mut now_pid) } != tid
            || now_pid != pid
            || unsafe { GetAncestor(hwnd, GA_PARENT) } != parent_hwnd
        {
            return Err(io::Error::other("child window changed"));
        }
        children.push(ChildWindowOwner {
            number,
            pid,
            tid,
            class: String::from_utf16(&class[..class_len as usize])
                .map_err(|_| io::ErrorKind::InvalidData)?,
        });
    }
    Ok(children)
}

pub fn windows_system_directory() -> io::Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut path = vec![0; 32768];
    // The buffer is writable and includes space for the terminator.
    let len = unsafe { GetSystemDirectoryW(path.as_mut_ptr(), path.len() as u32) } as usize;
    if len == 0 || len >= path.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(PathBuf::from(std::ffi::OsString::from_wide(&path[..len])))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, WNDCLASSW, WS_CHILD,
        WS_OVERLAPPEDWINDOW,
    };

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    /// A hidden window of `class`, registered in this process on first use.
    fn window(class: &str, parent: HWND) -> HWND {
        let name = wide(class);
        // A null module name reads this executable's own module handle.
        let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
        let spec = WNDCLASSW {
            lpfnWndProc: Some(DefWindowProcW),
            hInstance: instance,
            lpszClassName: name.as_ptr(),
            ..unsafe { std::mem::zeroed() }
        };
        // Registering twice fails harmlessly; the class name stays valid.
        unsafe { RegisterClassW(&spec) };
        let style = if parent.is_null() {
            WS_OVERLAPPEDWINDOW
        } else {
            WS_CHILD
        };
        // No WS_VISIBLE: these windows never appear on the desktop.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                name.as_ptr(),
                name.as_ptr(),
                style,
                0,
                0,
                100,
                100,
                parent,
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null(), "{}", io::Error::last_os_error());
        hwnd
    }

    #[test]
    fn a_console_window_counts_for_its_own_process_only() {
        crate::test_desktop::with_window_fixture(|| {
            let pid = std::process::id();
            window("CkPlainFixture", std::ptr::null_mut());
            assert!(!has_console_window(pid).unwrap());
            window("ConsoleWindowClass", std::ptr::null_mut());
            assert!(has_console_window(pid).unwrap());
            // Process 4 is Windows itself.
            assert!(!has_console_window(4).unwrap());
        });
    }

    #[test]
    fn direct_children_report_owner_and_class_but_not_grandchildren() {
        crate::test_desktop::with_window_fixture(|| {
            let frame = window("ApplicationFrameWindow", std::ptr::null_mut());
            let content = window("Windows.UI.Core.CoreWindow", frame);
            window("CkNestedFixture", content);
            let children = direct_child_window_owners(frame as usize as u32).unwrap();
            let pid = std::process::id();
            assert_eq!(children.len(), 1, "{children:?}");
            assert_eq!(children[0].number, content as usize as u32);
            assert_eq!(children[0].pid, pid);
            assert_eq!(children[0].class, "Windows.UI.Core.CoreWindow");
            assert_ne!(children[0].tid, 0);
            // The content window is owned by the frame's own process, so the
            // frame has no foreign content owner to be attributed to.
            assert_eq!(
                window_identity_facts(frame as usize as u32).unwrap().pid,
                children[0].pid
            );
            // Destroying the parent destroys its children.
            assert_ne!(unsafe { DestroyWindow(frame) }, 0);
        });
    }
}
