//! Owned Win32 windows. No desktop messages are sent to arbitrary windows.

use super::{io, window_identity_facts, window_owner, Duration, Instant, Path, Result, Run};
use cerebellum_windows::{
    foreground_window_number, post_input, set_foreground_window, RawInputPost,
};
use std::{
    ffi::{c_void, OsStr},
    os::windows::ffi::OsStrExt,
    process::{Child, Command},
    ptr::{null, null_mut},
};

pub(super) mod attended;
mod prompt;
pub(super) use prompt::title_bar;

pub(super) const FIRST: &str = "CK Desk Fixture A";
pub(super) const SECOND: &str = "CK Desk Fixture B";
pub(super) const HANDOFF_TITLE: &str = "Click this window to continue the desk check";
pub(super) const HANDOFF_BANNER: &str = "CLICK THIS WINDOW'S TITLE BAR";
const COVER: &str = "CK Desk Fixture Cover";
const CLASS: &str = "CerebellumDeskFixture";
pub(super) const CHANGE: u32 = 0x8001;
pub(super) const STALL: u32 = 0x8002;
const ACTIVATE_COVER: u32 = 0x8003;
const DESTROY_INVOKE: u32 = 0x8004;
const HANDOFF_PROMPT: u32 = 0x8005;
pub(super) const BLOCK_POSTS: &str = "CerebellumDeskBlockPosts";
pub(super) const BLOCK_COMPLETED: &str = "CerebellumDeskBlockCompleted";
pub(super) const STALL_COMPLETED: &str = "CerebellumDeskStallCompleted";
const WM_CLOSE: u32 = 0x0010;
const WM_NCDESTROY: u32 = 0x0082;
const EDIT: i32 = 101;
const LABEL: i32 = 102;
const INVOKE: i32 = 103;
const BLOCK: i32 = 104;
const PASSWORD: i32 = 105;

pub(super) struct Process(Child);

impl Process {
    pub(super) fn spawn(command: &mut Command) -> io::Result<Self> {
        cerebellum_windows::spawn::spawn_command(command).map(Self)
    }

    pub(super) fn pid(&self) -> u32 {
        self.0.id()
    }

    pub(super) fn wait_for(
        &mut self,
        timeout: Duration,
    ) -> io::Result<Option<std::process::ExitStatus>> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.0.try_wait()? {
                return Ok(Some(status));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub(super) fn windows(&mut self) -> Result<Vec<cerebellum_windows::WindowIdentityFacts>> {
        if self.0.try_wait()?.is_some() {
            return Ok(Vec::new());
        }
        Ok(cerebellum_windows::desktop_window_numbers()?
            .into_iter()
            .filter_map(|number| window_identity_facts(number).ok())
            .filter(|window| window.pid == self.pid() && window.visible_style)
            .collect())
    }

    pub(super) fn send(&mut self, number: u32, message: u32) -> io::Result<()> {
        self.post(number, message, 0, 0)
    }

    pub(super) fn request_cover_activation(
        &mut self,
        number: u32,
        cover: &mut Self,
        covering: u32,
    ) -> io::Result<()> {
        if cover.0.try_wait()?.is_some() || fixture_owner(covering, COVER) != Some(cover.pid()) {
            return Err(io::Error::other(
                "cover HWND is no longer owned by the fixture",
            ));
        }
        self.post(
            number,
            ACTIVATE_COVER,
            covering as usize,
            cover.pid() as isize,
        )
    }

    fn post(&mut self, number: u32, message: u32, w: usize, l: isize) -> io::Result<()> {
        if self.0.try_wait()?.is_some()
            || !window_owner(number).is_ok_and(|(pid, _)| pid == self.pid())
        {
            return Err(io::Error::other(
                "window is no longer owned by the probe fixture",
            ));
        }
        // SAFETY: HWND ownership was just checked on our retained child. These
        // fixture messages have integer arguments and never transfer pointers.
        if unsafe { PostMessageW(number as Hwnd, message, w, l) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn minimize(&mut self, number: u32) -> io::Result<()> {
        if self.0.try_wait()?.is_some()
            || !window_owner(number).is_ok_and(|(pid, _)| pid == self.pid())
        {
            return Err(io::Error::other(
                "window is no longer owned by the probe fixture",
            ));
        }
        // SAFETY: the retained fixture process owns this HWND; SW_SHOWMINNOACTIVE.
        unsafe { ShowWindow(number as Hwnd, 7) };
        Ok(())
    }

    pub(super) fn close(&mut self, number: u32) -> io::Result<()> {
        self.send(number, WM_CLOSE)
    }

    pub(super) fn invoke_control(&self, frame: u32) -> Option<u32> {
        if fixture_owner(frame, SECOND) != Some(self.pid()) {
            return None;
        }
        // SAFETY: this reads the child of the exact owned B window by its control ID.
        let control = unsafe { GetDlgItem(frame as Hwnd, INVOKE) } as usize as u32;
        window_owner(control)
            .is_ok_and(|(pid, _)| pid == self.pid())
            .then_some(control)
    }

    pub(super) fn destroy_invoke(&mut self, frame: u32, control: u32) -> io::Result<()> {
        if self.invoke_control(frame) != Some(control) {
            return Err(io::Error::other(
                "owned B no longer has the referenced button",
            ));
        }
        self.post(frame, DESTROY_INVOKE, control as usize, 0)
    }

    pub(super) fn count(&self, frame: u32, property: &str) -> Option<usize> {
        if fixture_owner(frame, FIRST) != Some(self.pid()) {
            return None;
        }
        window_count(frame as Hwnd, property)
    }

    pub(super) fn handoff_prompt(
        &mut self,
        frame: u32,
        sibling: u32,
        visible: bool,
    ) -> io::Result<()> {
        if self.0.try_wait()?.is_some()
            || !window_owner(frame).is_ok_and(|(pid, _)| pid == self.pid())
        {
            return Err(io::Error::other(
                "handoff window is no longer owned by the probe fixture",
            ));
        }
        let mut result = 0;
        // SAFETY: this sends integers to the retained fixture's own window. The
        // helper acknowledges only after it has applied or removed its prompt.
        let replied = unsafe {
            SendMessageTimeoutW(
                frame as Hwnd,
                HANDOFF_PROMPT,
                usize::from(visible),
                sibling as isize,
                0x0003,
                2_000,
                &mut result,
            ) // SMTO_BLOCK | SMTO_ABORTIFHUNG
        };
        if replied != 0 && result != 0 {
            Ok(())
        } else {
            Err(io::Error::other(
                "owned fixture did not acknowledge the handoff layout",
            ))
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // Child retains its kernel handle; a reused PID is never signalled.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(super) fn helper(mode: &str) -> i32 {
    if Run::scratch().is_err() {
        return 2;
    }
    match mode {
        crate::input_cues::MODE => attended::helper(),
        "--fixture" | "--fixture-cover" => {
            i32::from(make_windows(mode == "--fixture-cover").is_err())
        }
        "--independent-input" => {
            let mut args = std::env::args().skip(2);
            let Some(number) = args.next().and_then(|arg| arg.parse::<u32>().ok()) else {
                return 2;
            };
            let Some(pid) = args.next().and_then(|arg| arg.parse::<u32>().ok()) else {
                return 2;
            };
            let deadline = Instant::now() + Duration::from_secs(3);
            while foreground_window_number() != Some(number) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            if !window_identity_facts(number)
                .is_ok_and(|window| window.pid == pid && window.class == CLASS)
                || foreground_window_number() != Some(number)
            {
                return 2;
            }
            let posts = [false, true].map(|up| RawInputPost::VirtualKey {
                key: 0x87,
                up,
                extended: false,
            });
            // F24 is non-printing. The extra-info value is zero, not the tag
            // that lets the native input observer recognize its own SendInput.
            i32::from(post_input(0, &posts) != posts.len())
        }
        _ => 2,
    }
}

type Hwnd = *mut c_void;
type Handle = *mut c_void;
type WndProc = unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize;

#[repr(C)]
struct WindowClass {
    style: u32,
    proc: WndProc,
    class_extra: i32,
    window_extra: i32,
    instance: Handle,
    icon: Handle,
    cursor: Handle,
    background: Handle,
    menu: *const u16,
    name: *const u16,
}

#[repr(C)]
struct Message {
    window: Hwnd,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    point: [i32; 2],
    private: u32,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterClassW(class: *const WindowClass) -> u16;
    fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: Hwnd,
        menu: Handle,
        instance: Handle,
        params: Handle,
    ) -> Hwnd;
    fn DefWindowProcW(window: Hwnd, msg: u32, w: usize, l: isize) -> isize;
    fn ShowWindow(window: Hwnd, how: i32) -> i32;
    fn GetMessageW(message: *mut Message, window: Hwnd, min: u32, max: u32) -> i32;
    fn TranslateMessage(message: *const Message) -> i32;
    fn DispatchMessageW(message: *const Message) -> isize;
    fn GetDlgItem(window: Hwnd, id: i32) -> Hwnd;
    fn DestroyWindow(window: Hwnd) -> i32;
    fn GetPropW(window: Hwnd, name: *const u16) -> Handle;
    fn RemovePropW(window: Hwnd, name: *const u16) -> Handle;
    fn SetPropW(window: Hwnd, name: *const u16, value: Handle) -> i32;
    fn SetWindowTextW(window: Hwnd, text: *const u16) -> i32;
    fn PostMessageW(window: Hwnd, msg: u32, w: usize, l: isize) -> i32;
    fn SendMessageTimeoutW(
        window: Hwnd,
        msg: u32,
        w: usize,
        l: isize,
        flags: u32,
        timeout: u32,
        result: *mut usize,
    ) -> isize;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> Handle;
    fn LocalFree(handle: Handle) -> Handle;
}

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

fn fixture_owner(hwnd: u32, title: &str) -> Option<u32> {
    let window = window_identity_facts(hwnd).ok()?;
    (window.class == CLASS && window.title == title && window.visible_style).then_some(window.pid)
}

fn window_count(window: Hwnd, property: &str) -> Option<usize> {
    // SAFETY: the name is terminated. The window property stores an integer,
    // not a pointer to data. Null means the fixture did not publish the count.
    let value = unsafe { GetPropW(window, wide(property).as_ptr()) } as usize;
    value.checked_sub(1)
}

fn set_window_count(window: Hwnd, property: &str, count: usize) -> bool {
    // SAFETY: the name is terminated. Store count + 1 so zero is distinguishable
    // from a missing property; nothing ever dereferences this value.
    (unsafe { SetPropW(window, wide(property).as_ptr(), (count + 1) as Handle) }) != 0
}

fn increment(window: Hwnd, property: &str) {
    if let Some(count) = window_count(window, property) {
        set_window_count(window, property, count + 1);
    }
}

unsafe extern "system" fn window_proc(window: Hwnd, message: u32, w: usize, l: isize) -> isize {
    if message == WM_NCDESTROY {
        for property in [BLOCK_POSTS, BLOCK_COMPLETED, STALL_COMPLETED] {
            // SAFETY: clean up our own properties on the window being destroyed.
            unsafe { RemovePropW(window, wide(property).as_ptr()) };
        }
    }
    if message == ACTIVATE_COVER {
        let source = window as usize as u32;
        let cover = w as u32;
        // The foreground fixture thread can ask Win32 to activate the cover.
        // A queued request must not act if focus or either owner has changed.
        if crate::setup::may_transfer_foreground(
            foreground_window_number,
            (source, std::process::id()),
            (cover, l as u32),
            |hwnd| fixture_owner(hwnd, if hwnd == source { FIRST } else { COVER }),
        ) {
            set_foreground_window(cover);
        }
        return 0;
    }
    if message == DESTROY_INVOKE {
        if fixture_owner(window as usize as u32, SECOND) == Some(std::process::id()) {
            // SAFETY: the fixture thread destroys only its own B window's child
            // and only if it still has the expected HWND.
            unsafe {
                let control = GetDlgItem(window, INVOKE);
                if !control.is_null() && control as usize == w {
                    DestroyWindow(control);
                }
            }
        }
        return 0;
    }
    if message == HANDOFF_PROMPT {
        return isize::from(prompt::present(window, l as u32, w != 0));
    }
    let mut completed = None;
    let text = match (message, (w & 0xffff) as i32) {
        (0x0111, INVOKE) => "CK DESK INVOKED",
        (0x0111, BLOCK) => {
            // SAFETY: compare the notification's sender to our own child HWND.
            let button = unsafe { GetDlgItem(window, BLOCK) };
            if button.is_null() || l as Hwnd != button {
                // SAFETY: forward the untouched message delivered by user32.
                return unsafe { DefWindowProcW(window, message, w, l) };
            }
            increment(window, BLOCK_POSTS);
            std::thread::sleep(crate::setup::BLOCK_HOLD);
            completed = Some(BLOCK_COMPLETED);
            "CK DESK BLOCK FINISHED"
        }
        (STALL, _) => {
            std::thread::sleep(Duration::from_secs(5));
            completed = Some(STALL_COMPLETED);
            "CK DESK RESUMED"
        }
        (CHANGE, _) => "CK DESK CHANGED CONTENT 88888888888888",
        _ => {
            // SAFETY: forward the untouched message delivered by user32.
            return unsafe { DefWindowProcW(window, message, w, l) };
        }
    };
    // SAFETY: the synchronous call borrows a terminated buffer and the HWND
    // passed here is the child control of this procedure's own window.
    unsafe { SetWindowTextW(GetDlgItem(window, LABEL), wide(text).as_ptr()) };
    if let Some(property) = completed {
        increment(window, property);
    }
    0
}

fn make_windows(cover: bool) -> io::Result<()> {
    let class = wide(CLASS);
    // SAFETY: all string pointers are terminated and live for the calls; the
    // null module name selects this executable, and the window proc is static.
    unsafe {
        let instance = GetModuleHandleW(null());
        let descriptor = WindowClass {
            style: 0,
            proc: window_proc,
            class_extra: 0,
            window_extra: 0,
            instance,
            icon: null_mut(),
            cursor: null_mut(),
            background: 6 as Handle,
            menu: null(),
            name: class.as_ptr(),
        };
        if RegisterClassW(&descriptor) == 0 {
            return Err(io::Error::last_os_error());
        }
        let titles: &[_] = if cover { &[COVER] } else { &[FIRST, SECOND] };
        for &title in titles {
            let frame = CreateWindowExW(
                0,
                class.as_ptr(),
                wide(title).as_ptr(),
                0x00cf0000,
                80,
                if title == SECOND { 125 } else { 80 },
                510,
                325,
                null_mut(),
                null_mut(),
                instance,
                null_mut(),
            );
            if frame.is_null() {
                return Err(io::Error::last_os_error());
            }
            if title == FIRST {
                for property in [BLOCK_POSTS, BLOCK_COMPLETED, STALL_COMPLETED] {
                    if !set_window_count(frame, property, 0) {
                        return Err(io::Error::last_os_error());
                    }
                }
            }
            for (index, (kind, text, id, flags)) in [
                ("Static", "CK DESK CONTENT BEFORE", LABEL, 0),
                ("Edit", "CK DESK ORDINARY", EDIT, 0x0080_0000),
                ("Edit", "", PASSWORD, 0x0080_0020),
                ("Button", "CK DESK INVOKE", INVOKE, 0),
                ("Button", "CK DESK BLOCK", BLOCK, 0),
            ]
            .into_iter()
            .enumerate()
            {
                let control = CreateWindowExW(
                    0,
                    wide(kind).as_ptr(),
                    wide(text).as_ptr(),
                    0x5000_0000 | flags,
                    15,
                    15 + index as i32 * 46,
                    455,
                    36,
                    frame,
                    id as Handle,
                    instance,
                    null_mut(),
                );
                if control.is_null() {
                    return Err(io::Error::last_os_error());
                }
            }
            ShowWindow(frame, 4); // SW_SHOWNOACTIVATE
        }
        let mut message = std::mem::zeroed();
        loop {
            match GetMessageW(&mut message, null_mut(), 0, 0) {
                -1 => return Err(io::Error::last_os_error()),
                0 => return Ok(()),
                _ => {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        }
    }
}

#[repr(C)]
struct AclHeader {
    revision: u8,
    spare: u8,
    size: u16,
    count: u16,
    spare2: u16,
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn GetNamedSecurityInfoW(
        name: *const u16,
        object: u32,
        information: u32,
        owner: *mut Handle,
        group: *mut Handle,
        dacl: *mut *mut AclHeader,
        sacl: *mut Handle,
        sd: *mut Handle,
    ) -> u32;
    fn GetSecurityDescriptorControl(sd: Handle, control: *mut u16, revision: *mut u32) -> i32;
    fn ConvertSidToStringSidW(sid: Handle, text: *mut *mut u16) -> i32;
    fn GetAce(acl: *const AclHeader, index: u32, ace: *mut Handle) -> i32;
}

struct Local(Handle);

impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: returned by an API that transfers a LocalFree allocation.
        unsafe { LocalFree(self.0) };
    }
}

fn sid_string(sid: Handle) -> io::Result<String> {
    let mut text = null_mut();
    // SAFETY: the SID is borrowed from a live descriptor/ACE. The output is
    // an allocated, NUL-terminated UUID string owned until Local is dropped.
    unsafe {
        if ConvertSidToStringSidW(sid, &mut text) == 0 {
            return Err(io::Error::last_os_error());
        }
        let _owned = Local(text.cast());
        let len = (0..).take_while(|&n| *text.add(n) != 0).count();
        Ok(String::from_utf16_lossy(std::slice::from_raw_parts(
            text, len,
        )))
    }
}

pub(super) fn require_private_directory(path: &Path) -> io::Result<()> {
    let refuse = || {
        io::Error::other("scratch must have a protected ACL owned by the console user, with only the user and SYSTEM allowed")
    };
    let user = cerebellum_windows::current_process_token_user_sid()?;
    let (mut owner, mut acl, mut sd) = (null_mut(), null_mut::<AclHeader>(), null_mut());
    // SAFETY: the filesystem API returns a single owned descriptor and borrowed
    // pointers into it. GetAce walks only that descriptor's validated ACL.
    unsafe {
        let status = GetNamedSecurityInfoW(
            wide(path).as_ptr(),
            1,
            0x01 | 0x04,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut sd,
        );
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let _owned = Local(sd);
        let (mut control, mut revision) = (0, 0);
        if owner.is_null()
            || acl.is_null()
            || sid_string(owner)? != user
            || GetSecurityDescriptorControl(sd, &mut control, &mut revision) == 0
            || control & 0x1000 == 0
        {
            return Err(refuse());
        }
        for index in 0..u32::from((*acl).count) {
            let mut ace = null_mut();
            if GetAce(acl, index, &mut ace) == 0 {
                return Err(io::Error::last_os_error());
            }
            let bytes = ace.cast::<u8>();
            // ACCESS_ALLOWED_ACE: 4-byte header, 4-byte access mask, then SID.
            if *bytes != 0 {
                return Err(refuse());
            }
            let allowed = sid_string(bytes.add(8).cast())?;
            if allowed != user && allowed != "S-1-5-18" {
                return Err(refuse());
            }
        }
    }
    Ok(())
}
