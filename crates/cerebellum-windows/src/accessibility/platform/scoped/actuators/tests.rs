use super::*;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use windows_sys::Win32::Foundation::{HINSTANCE, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

static PRESSED: AtomicU32 = AtomicU32::new(0);
/// The control whose press closes the fixture window, as Send or OK does.
const CLOSE: u32 = 5;

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_COMMAND && wparam >> 16 == 0 {
        let control = (wparam & 0xffff) as u32;
        PRESSED.store(control, Ordering::Release);
        if control == CLOSE {
            // SAFETY: This runs on the thread that created this window.
            unsafe {
                DestroyWindow(hwnd);
                PostQuitMessage(0);
            }
            return 0;
        }
    }
    // SAFETY: Forward the owning thread's unmodified message to Windows.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

struct Controls {
    window: u32,
    buttons: [u32; 2],
    checkbox: u32,
    edit: u32,
    close: u32,
    thread: Option<thread::JoinHandle<()>>,
}

impl Controls {
    fn new() -> Self {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let gui = thread::spawn(move || {
            let class = wide("STATIC");
            let window_title = wide("Cerebellum addressed controls test");
            // SAFETY: All windows are created and destroyed on this thread.
            // Class and title buffers remain live for their Win32 calls.
            unsafe {
                let module: HINSTANCE = GetModuleHandleW(ptr::null());
                let window = CreateWindowExW(
                    0,
                    class.as_ptr(),
                    window_title.as_ptr(),
                    WS_OVERLAPPEDWINDOW,
                    50,
                    50,
                    340,
                    260,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    module,
                    ptr::null(),
                );
                assert!(
                    !window.is_null(),
                    "CreateWindowExW(fixture parent): {}",
                    std::io::Error::last_os_error()
                );
                assert_ne!(
                    SetWindowLongPtrW(window, GWLP_WNDPROC, window_proc as *const () as isize),
                    0,
                    "SetWindowLongPtrW(GWLP_WNDPROC): {}",
                    std::io::Error::last_os_error()
                );
                let child = |class: &str, title: &str, style: i32, id: usize, y: i32| {
                    let hwnd = CreateWindowExW(
                        0,
                        wide(class).as_ptr(),
                        wide(title).as_ptr(),
                        WS_CHILD | WS_VISIBLE | style as u32,
                        10,
                        y,
                        200,
                        30,
                        window,
                        id as HMENU,
                        module,
                        ptr::null(),
                    );
                    assert!(
                        !hwnd.is_null(),
                        "CreateWindowExW({class}, control {id}): {}",
                        std::io::Error::last_os_error()
                    );
                    hwnd as usize as u32
                };
                let buttons = [
                    child("Button", "Identical", BS_PUSHBUTTON, 1, 10),
                    child("Button", "Identical", BS_PUSHBUTTON, 2, 50),
                ];
                let checkbox = child("Button", "Check", BS_AUTOCHECKBOX, 3, 90);
                let edit = child("Edit", "before", ES_AUTOHSCROLL, 4, 130);
                let close = child("Button", "Close", BS_PUSHBUTTON, CLOSE as usize, 170);
                ShowWindow(window, SW_SHOWNOACTIVATE);
                if tx
                    .send((window as usize as u32, buttons, checkbox, edit, close))
                    .is_ok()
                {
                    let mut message = MSG::default();
                    while GetMessageW(&mut message, ptr::null_mut(), 0, 0) > 0 {
                        if message.hwnd == window && message.message == WM_CLOSE {
                            break;
                        }
                        DispatchMessageW(&message);
                    }
                }
                DestroyWindow(window);
            }
        });
        let (window, buttons, checkbox, edit, close) = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("receive fixture window handles");
        Self {
            window,
            buttons,
            checkbox,
            edit,
            close,
            thread: Some(gui),
        }
    }
}

impl Drop for Controls {
    fn drop(&mut self) {
        // SAFETY: The fixture thread created and owns this exact window.
        if unsafe { PostMessageW(self.window as usize as HWND, WM_CLOSE, 0, 0) } != 0 {
            self.thread.take().unwrap().join().unwrap();
        }
    }
}

struct FixtureFailure {
    step: &'static str,
    call: Option<&'static str>,
    cause: Failure,
    detail: Option<diagnostic::Detail>,
}

impl From<Failure> for FixtureFailure {
    fn from(cause: Failure) -> Self {
        Self {
            step: "scoped UIA setup or worker supervision",
            call: None,
            cause,
            detail: diagnostic::take(),
        }
    }
}

impl FixtureFailure {
    fn in_step(self, step: &'static str) -> Self {
        Self { step, ..self }
    }
}

impl std::fmt::Display for FixtureFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.step)?;
        if let Some(call) = self.call {
            write!(f, " ({call})")?;
        }
        write!(f, ": {:?}", self.cause)?;
        if let Some(detail) = &self.detail {
            write!(f, " [{detail}]")?;
        }
        Ok(())
    }
}

fn uia_call<T>(call: &'static str, result: Result<T, Failure>) -> Result<T, FixtureFailure> {
    result.map_err(|cause| FixtureFailure {
        call: Some(call),
        ..cause.into()
    })
}

fn detail_suffix() -> String {
    diagnostic::take()
        .map(|detail| format!(" [{detail}]"))
        .unwrap_or_default()
}

fn exercise_owned_controls() {
    diagnostic::clear();
    let controls = Controls::new();
    let pid = std::process::id();
    let start = process_start_time(pid);
    let ProcessStartTime::Started(generation) = start else {
        panic!("read fixture process creation time: {start:?}");
    };
    let end = Instant::now() + Duration::from_secs(5);
    let [first, second] = controls.buttons;
    let (window, checkbox, edit) = (controls.window, controls.checkbox, controls.edit);
    let close = controls.close;
    let result = with_scoped_uia(pid, generation, end, move |uia| {
        // Foreground belongs to the desktop, not to an addressed UIA call.
        // Check the refound child and its effects, not the runner's foreground.
        let element = |window| uia_call("look up element by HWND", uia.at_window(window));
        let check_target = |found: &UiaElementRef, child| -> Result<(), FixtureFailure> {
            assert_eq!(
                crate::root_window_number(child),
                Some(window),
                "read refound control's root HWND"
            );
            assert_eq!(uia_call("read refound element PID", uia.pid(found))?, pid);
            assert!(uia_call(
                "compare refound element with child",
                uia.same(found, &element(child)?)
            )?);
            Ok(())
        };
        let id = |window, step| {
            let target = element(window).map_err(|error| error.in_step(step))?;
            uia_call("read runtime ID", uia.runtime_id(&target))
                .map_err(|error| error.in_step(step))
                .map(|id| id.unwrap_or_else(|| panic!("{step}: no runtime ID{}", detail_suffix())))
        };
        let left = id(first, "identify first button")?;
        let right = id(second, "identify second button")?;
        assert_ne!(left, right);
        let sent = std::cell::Cell::new(0);
        let sending = || sent.set(sent.get() + 1);
        // This control exposes Invoke; requesting Toggle must not fall back to it.
        let rejected = uia
            .toggle_at(window, &right, |_| Ok::<_, Failure>(()), &sending)
            .is_err();
        diagnostic::clear();
        assert!(rejected, "Toggle accepted an Invoke-only button");
        let refused = uia.invoke_at(window, &right, |_| Err(Failure::TargetGone), &sending);
        assert_eq!(refused, Err(Failure::TargetGone));
        assert_eq!(PRESSED.load(Ordering::Acquire), 0);
        assert_eq!(sent.get(), 0, "a refused action counted as sent");
        uia.invoke_at(
            window,
            &right,
            |found| check_target(found, second),
            &sending,
        )
        .map_err(|error| error.in_step("invoke second button"))?;
        while PRESSED.load(Ordering::Acquire) == 0 && Instant::now() < end {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(PRESSED.load(Ordering::Acquire), 2);
        assert_eq!(sent.get(), 1);
        uia.toggle_at(
            window,
            &id(checkbox, "identify checkbox")?,
            |found| check_target(found, checkbox),
            &sending,
        )
        .map_err(|error| error.in_step("toggle checkbox"))?;
        let mut checked = 0;
        // SAFETY: BM_GETCHECK takes no input pointers; checked is writable and
        // the test retains the checkbox HWND until this callback returns.
        assert_ne!(
            unsafe {
                SendMessageTimeoutW(
                    checkbox as usize as HWND,
                    BM_GETCHECK,
                    0,
                    0,
                    SMTO_ABORTIFHUNG,
                    1000,
                    &mut checked,
                )
            },
            0,
            "SendMessageTimeoutW(BM_GETCHECK): {}",
            std::io::Error::last_os_error()
        );
        assert_eq!(checked, 1);
        uia.set_value_at(
            window,
            &id(edit, "identify edit control")?,
            "after λ",
            |found, read_only| {
                assert!(!read_only);
                check_target(found, edit)
            },
            &sending,
        )
        .map_err(|error| error.in_step("set edit value"))?;
        let edit_element = element(edit).map_err(|error| error.in_step("read back edit value"))?;
        assert_eq!(
            uia_call("read current value", uia.current_value(&edit_element))
                .map_err(|error| error.in_step("read back edit value"))?
                .as_deref(),
            Some("after λ"),
            "read back edit value{}",
            detail_suffix()
        );
        assert_eq!(sent.get(), 3);
        // Whatever the provider answers when a press closes its own window,
        // the action counts as sent.
        let _: Result<(), Failure> = uia.invoke_at(
            window,
            &id(close, "identify close button")?,
            |_| Ok(()),
            &sending,
        );
        assert_eq!(sent.get(), 4);
        while crate::root_window_number(close).is_some() && Instant::now() < end {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(PRESSED.load(Ordering::Acquire), CLOSE);
        assert_eq!(crate::root_window_number(close), None);
        Ok::<(), FixtureFailure>(())
    });
    if let Err(error) = result {
        panic!("{error}");
    }
}

#[test]
fn scoped_uia_fixture_failure_consumes_diagnostic() {
    diagnostic::clear();
    let expired: Result<(), FixtureFailure> = with_scoped_uia(0, 0, Instant::now(), |_| {
        panic!("an expired request must not enter the callback")
    });
    let failure = expired.unwrap_err();
    assert_eq!(failure.cause, Failure::RetryableDeadlineExceeded);
    assert_eq!(
        failure.to_string(),
        "scoped UIA setup or worker supervision: RetryableDeadlineExceeded [deadline expired before worker admission]"
    );
    assert!(FixtureFailure::from(Failure::PlatformReadFailed)
        .detail
        .is_none());

    let mapped =
        hresult(E_ACCESSDENIED).map_err(|code| failure_for_hresult(code, TargetState::Same));
    let failure = uia_call("read current value", mapped)
        .unwrap_err()
        .in_step("read back edit value");
    assert_eq!(
        failure.to_string(),
        "read back edit value (read current value): PermissionRequired [UIA COM call: HRESULT 0x80070005]"
    );
    assert!(FixtureFailure::from(Failure::PlatformReadFailed)
        .detail
        .is_none());
}

#[test]
fn github_hosted_scoped_uia_actuates_only_owned_controls() {
    if std::env::var("GITHUB_ACTIONS").as_deref() == Ok("true")
        && std::env::var("RUNNER_ENVIRONMENT").as_deref() == Ok("github-hosted")
        && std::env::var("RUNNER_ARCH").as_deref() == Ok("X64")
    {
        crate::test_desktop::with_window_fixture(exercise_owned_controls);
    }
}
