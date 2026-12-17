//! A disposable window for the attended picture-text desk test. Desk-only:
//! never run in CI, and started only by `picture_text_desk_test`.
//!
//! One process opens one to three windows, each drawing its own content with
//! no accessibility children of its own: window A draws "Save copy" inside a
//! rectangle, window B draws "Cancel" inside a rectangle, and the blank
//! window draws nothing. Each title is synthetic, kept out of the drawn title
//! bar so text recognition sees only the drawn label.
//!
//! Every click, key press or scroll any window receives is counted. The count
//! is shown as dots along the bottom of each labelled window (red for clicks,
//! blue for keys, grey for scrolls; no dots means zero) and written to the
//! `counter` file in the state folder, which the driver reads back. The
//! program closes its windows and exits once the driver creates `quit` there.
//!
//! `picture_text_window --state-dir <dir> --windows a[,b][,blank]`

#[path = "support/picture_text_desk/protocol.rs"]
#[allow(dead_code)]
mod protocol;

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(args) = protocol::parse_window_args(&args) else {
        return 2;
    };
    if !private_state_dir(&args.state_dir) {
        return 2;
    }
    platform::run(args)
}

/// The driver creates a fresh state folder for each launch. Refuse a
/// symlink, a missing folder or one that already holds a ready report.
fn private_state_dir(dir: &std::path::Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok_and(|metadata| metadata.is_dir())
        && !dir.join(protocol::READY_FILE).exists()
}

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    pub fn run(_: super::protocol::WindowArgs) -> i32 {
        2
    }
}

/// Counts shared by every window of this process.
#[cfg(any(target_os = "macos", windows))]
mod counts {
    use super::protocol::{self, Counter};
    use std::path::PathBuf;
    use std::sync::{Mutex, OnceLock};

    pub enum Input {
        Click,
        Key,
        Scroll,
    }

    static STATE_DIR: OnceLock<PathBuf> = OnceLock::new();
    static COUNTER: Mutex<Counter> = Mutex::new(Counter {
        clicks: 0,
        keys: 0,
        scrolls: 0,
    });

    pub fn start(dir: PathBuf) -> std::io::Result<()> {
        protocol::write_whole(&dir, protocol::COUNTER_FILE, &Counter::default().text())?;
        let _ = STATE_DIR.set(dir);
        Ok(())
    }

    pub fn record(input: Input) {
        let mut counter = COUNTER.lock().unwrap_or_else(|poison| poison.into_inner());
        match input {
            Input::Click => counter.clicks += 1,
            Input::Key => counter.keys += 1,
            Input::Scroll => counter.scrolls += 1,
        }
        if let Some(dir) = STATE_DIR.get() {
            // A failed write leaves the old count, which the driver reads as a
            // count that did not move; the dots on screen still show it.
            let _ = protocol::write_whole(dir, protocol::COUNTER_FILE, &counter.text());
        }
    }

    pub fn current() -> Counter {
        *COUNTER.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    pub fn quit_requested() -> bool {
        STATE_DIR
            .get()
            .is_some_and(|dir| dir.join(protocol::QUIT_FILE).exists())
    }

    /// Dot colours and counts to draw, at most 20 of each kind.
    pub fn dots() -> [(usize, u64); 3] {
        let counter = current();
        [
            (0, counter.clicks.min(20)),
            (1, counter.keys.min(20)),
            (2, counter.scrolls.min(20)),
        ]
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod platform {
    //! AppKit through the Objective-C runtime. The view is a plain NSView,
    //! which is not an accessibility element, so the window lists only its
    //! own title-bar buttons.

    use super::counts::{self, Input};
    use super::protocol::{self, Mode, Ready, WindowArgs};
    use std::ffi::{c_char, c_void, CString};
    use std::sync::Mutex;

    type Id = *mut c_void;
    type Sel = *const c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Point {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Size {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect {
        origin: Point,
        size: Size,
    }

    #[repr(C)]
    struct Super {
        receiver: Id,
        class: Id,
    }

    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_allocateClassPair(superclass: Id, name: *const c_char, extra: usize) -> Id;
        fn objc_registerClassPair(class: Id);
        fn class_addMethod(class: Id, name: Sel, imp: *const c_void, types: *const c_char) -> u8;
        fn objc_msgSend();
        fn objc_msgSendSuper();
    }

    #[link(name = "AppKit", kind = "framework")]
    extern "C" {
        static NSFontAttributeName: Id;
        fn NSRectFill(rect: Rect);
    }

    const WIDTH: f64 = 520.0;
    const HEIGHT: f64 = 300.0;
    /// Titled, closable, miniaturizable, full-size content view.
    const STYLE: u64 = 1 | 2 | 4 | (1 << 15);
    const BUFFERED: u64 = 2;
    /// `NSFloatingWindowLevel`.
const FLOATING_WINDOW_LEVEL: i64 = 3;
const TITLE_HIDDEN: i64 = 1;
    const UTF8: u64 = 4;
    // NSEventType values for the inputs that count.
    const LEFT_DOWN: u64 = 1;
    const RIGHT_DOWN: u64 = 3;
    const KEY_DOWN: u64 = 10;
    const SCROLL: u64 = 22;
    const OTHER_DOWN: u64 = 25;

    /// Each content view's address with the mode it draws.
    static VIEWS: Mutex<Vec<(usize, Mode)>> = Mutex::new(Vec::new());

    fn name(text: &str) -> CString {
        CString::new(text).expect("selector and class names have no NUL")
    }

    unsafe fn class(text: &str) -> Id {
        unsafe { objc_getClass(name(text).as_ptr()) }
    }

    unsafe fn sel(text: &str) -> Sel {
        unsafe { sel_registerName(name(text).as_ptr()) }
    }

    /// `objc_msgSend` cast to the exact C signature `$ty` of the method.
    /// Use only inside an unsafe block, with the signature AppKit documents.
    macro_rules! send {
        ($ty:ty, $receiver:expr, $selector:expr $(, $arg:expr)*) => {
            std::mem::transmute::<unsafe extern "C" fn(), $ty>(objc_msgSend)(
                $receiver,
                sel($selector)
                $(, $arg)*
            )
        };
    }

    type Get = unsafe extern "C" fn(Id, Sel) -> Id;
    type Act = unsafe extern "C" fn(Id, Sel);
    type ActId = unsafe extern "C" fn(Id, Sel, Id);
    type ActFlag = unsafe extern "C" fn(Id, Sel, u8);

    unsafe fn string(text: &str) -> Id {
        unsafe {
            let allocated: Id = send!(Get, class("NSString"), "alloc");
            send!(
                unsafe extern "C" fn(Id, Sel, *const c_void, usize, u64) -> Id,
                allocated,
                "initWithBytes:length:encoding:",
                text.as_ptr().cast(),
                text.len(),
                UTF8
            )
        }
    }

    unsafe fn set_color(name: &str) {
        unsafe {
            let color: Id = send!(Get, class("NSColor"), name);
            send!(Act, color, "set");
        }
    }

    fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect {
            origin: Point { x, y },
            size: Size { width, height },
        }
    }

    extern "C" fn is_flipped(_: Id, _: Sel) -> u8 {
        1
    }

    extern "C" fn draw_rect(this: Id, _: Sel, _dirty: Rect) {
        let mode = VIEWS
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .iter()
            .find(|(view, _)| *view == this as usize)
            .map(|(_, mode)| *mode);
        // SAFETY: AppKit calls drawRect: on the main thread with this view's
        // graphics context current; every message below is to AppKit classes
        // with the signature named at the call.
        unsafe {
            set_color("whiteColor");
            NSRectFill(rect(0.0, 0.0, WIDTH, HEIGHT));
            let Some(label) = mode.and_then(Mode::label) else {
                return;
            };
            set_color("blackColor");
            let bezier = class("NSBezierPath");
            send!(
                unsafe extern "C" fn(Id, Sel, f64),
                bezier,
                "setDefaultLineWidth:",
                2.0
            );
            send!(
                unsafe extern "C" fn(Id, Sel, Rect),
                bezier,
                "strokeRect:",
                rect(140.0, 118.0, 240.0, 64.0)
            );
            let font: Id = send!(
                unsafe extern "C" fn(Id, Sel, f64) -> Id,
                class("NSFont"),
                "systemFontOfSize:",
                28.0
            );
            let attributes: Id = send!(
                unsafe extern "C" fn(Id, Sel, Id, Id) -> Id,
                class("NSDictionary"),
                "dictionaryWithObject:forKey:",
                font,
                NSFontAttributeName
            );
            let text = string(label);
            let size: Size = send!(
                unsafe extern "C" fn(Id, Sel, Id) -> Size,
                text,
                "sizeWithAttributes:",
                attributes
            );
            send!(
                unsafe extern "C" fn(Id, Sel, Point, Id),
                text,
                "drawAtPoint:withAttributes:",
                Point {
                    x: 260.0 - size.width / 2.0,
                    y: 150.0 - size.height / 2.0
                },
                attributes
            );
            send!(Act, text, "release");
            for (row, count) in counts::dots() {
                set_color(["systemRedColor", "systemBlueColor", "grayColor"][row]);
                for index in 0..count {
                    let dot = rect(
                        20.0 + index as f64 * 16.0,
                        232.0 + row as f64 * 18.0,
                        10.0,
                        10.0,
                    );
                    let path: Id = send!(
                        unsafe extern "C" fn(Id, Sel, Rect) -> Id,
                        bezier,
                        "bezierPathWithOvalInRect:",
                        dot
                    );
                    send!(Act, path, "fill");
                }
            }
        }
    }

    extern "C" fn send_event(this: Id, selector: Sel, event: Id) {
        // SAFETY: `event` is the NSEvent AppKit is delivering to this window.
        let kind: u64 = unsafe { send!(unsafe extern "C" fn(Id, Sel) -> u64, event, "type") };
        let input = match kind {
            LEFT_DOWN | RIGHT_DOWN | OTHER_DOWN => Some(Input::Click),
            KEY_DOWN => Some(Input::Key),
            SCROLL => Some(Input::Scroll),
            _ => None,
        };
        if let Some(input) = input {
            counts::record(input);
            redraw_all();
        }
        // SAFETY: forwards the event unchanged to NSWindow's own sendEvent:.
        unsafe {
            let parent = Super {
                receiver: this,
                class: class("NSWindow"),
            };
            let function = std::mem::transmute::<
                unsafe extern "C" fn(),
                unsafe extern "C" fn(*const Super, Sel, Id),
            >(objc_msgSendSuper);
            function(&parent, selector, event);
        }
    }

    extern "C" fn tick(_: Id, _: Sel, _timer: Id) {
        if counts::quit_requested() {
            // SAFETY: terminate: on the shared application ends the process.
            unsafe {
                let app: Id = send!(Get, class("NSApplication"), "sharedApplication");
                send!(ActId, app, "terminate:", std::ptr::null_mut());
            }
        }
    }

    fn redraw_all() {
        for (view, _) in VIEWS.lock().unwrap_or_else(|p| p.into_inner()).iter() {
            // SAFETY: each address is a live content view of this process.
            unsafe { send!(ActFlag, *view as Id, "setNeedsDisplay:", 1) };
        }
    }

    unsafe fn subclass(parent: &str, child: &str, methods: &[(&str, *const c_void, &str)]) -> Id {
        unsafe {
            let class = objc_allocateClassPair(class(parent), name(child).as_ptr(), 0);
            for (selector, imp, types) in methods {
                class_addMethod(class, sel(selector), *imp, name(types).as_ptr());
            }
            objc_registerClassPair(class);
            class
        }
    }

    pub fn run(args: WindowArgs) -> i32 {
        if counts::start(args.state_dir.clone()).is_err() {
            return 2;
        }
        // SAFETY: everything below runs on the main thread before and inside
        // the AppKit run loop, messaging AppKit with the documented signatures.
        unsafe {
            let window_class = subclass(
                "NSWindow",
                "CKPictureTextWindow",
                &[("sendEvent:", send_event as *const c_void, "v@:@")],
            );
            let view_class = subclass(
                "NSView",
                "CKPictureTextView",
                &[
                    (
                        "drawRect:",
                        draw_rect as *const c_void,
                        "v@:{CGRect={CGPoint=dd}{CGSize=dd}}",
                    ),
                    ("isFlipped", is_flipped as *const c_void, "c@:"),
                ],
            );
            let ticker_class = subclass(
                "NSObject",
                "CKPictureTextTicker",
                &[("tick:", tick as *const c_void, "v@:@")],
            );
            let app: Id = send!(Get, class("NSApplication"), "sharedApplication");
            // Regular, so the app is listed like any other with a Dock icon.
            let _: u8 = send!(
                unsafe extern "C" fn(Id, Sel, i64) -> u8,
                app,
                "setActivationPolicy:",
                0
            );
            send!(Act, app, "finishLaunching");
            let mut shown = Vec::new();
            for (index, mode) in args.modes.iter().enumerate() {
                let offset = index as f64 * 40.0;
                let allocated: Id = send!(Get, window_class, "alloc");
                let window: Id = send!(
                    unsafe extern "C" fn(Id, Sel, Rect, u64, u64, u8) -> Id,
                    allocated,
                    "initWithContentRect:styleMask:backing:defer:",
                    rect(160.0 + offset, 200.0 + offset, WIDTH, HEIGHT),
                    STYLE,
                    BUFFERED,
                    0
                );
                send!(ActFlag, window, "setReleasedWhenClosed:", 0);
                let title = string(mode.title());
                send!(ActId, window, "setTitle:", title);
                send!(Act, title, "release");
                send!(
                    unsafe extern "C" fn(Id, Sel, i64),
                    window,
                    "setTitleVisibility:",
                    TITLE_HIDDEN
                );
                send!(ActFlag, window, "setTitlebarAppearsTransparent:", 1);
                let view: Id = send!(Get, view_class, "alloc");
                let view: Id = send!(
                    unsafe extern "C" fn(Id, Sel, Rect) -> Id,
                    view,
                    "initWithFrame:",
                    rect(0.0, 0.0, WIDTH, HEIGHT)
                );
                VIEWS
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push((view as usize, *mode));
                send!(ActId, window, "setContentView:", view);
                // Float above the person's ordinary windows so a covered-window
                // refusal can't hide the picture under test. Order the window in
                // without activating the app or making the window key, so the
                // person's front app keeps the keyboard.
                send!(
                    unsafe extern "C" fn(Id, Sel, i64),
                    window,
                    "setLevel:",
                    FLOATING_WINDOW_LEVEL
                );
                send!(ActId, window, "orderFront:", std::ptr::null_mut());
                let number: i64 =
                    send!(unsafe extern "C" fn(Id, Sel) -> i64, window, "windowNumber");
                let Ok(number) = u64::try_from(number) else {
                    return 2;
                };
                shown.push((*mode, number));
            }
            // On macOS 27 the Dock keeps a full-screen window above every
            // ordinary window, and the service reads a covered window only
            // when its app is frontmost. Activate once, after all windows are
            // in, so the last-ordered window is the front one under test.
            send!(ActFlag, app, "activateIgnoringOtherApps:", 1);
            let ready = Ready {
                pid: std::process::id(),
                windows: shown,
            };
            if protocol::write_whole(&args.state_dir, protocol::READY_FILE, &ready.text()).is_err()
            {
                return 2;
            }
            let ticker: Id = send!(Get, ticker_class, "new");
            let _: Id = send!(
                unsafe extern "C" fn(Id, Sel, f64, Id, Sel, Id, u8) -> Id,
                class("NSTimer"),
                "scheduledTimerWithTimeInterval:target:selector:userInfo:repeats:",
                0.2,
                ticker,
                sel("tick:"),
                std::ptr::null_mut(),
                1
            );
            send!(Act, app, "run");
        }
        0
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod platform {
    //! Win32 windows painted with GDI. They create no child controls, so UI
    //! Automation lists only each window and its own title bar.

    use super::counts::{self, Input};
    use super::protocol::{self, Mode, Ready, WindowArgs};
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use std::sync::Mutex;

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

    #[repr(C)]
    #[derive(Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct Paint {
        dc: Handle,
        erase: i32,
        area: Rect,
        restore: i32,
        update: i32,
        reserved: [u8; 32],
    }

    #[repr(C)]
    struct ThemeOptions {
        flags: u32,
        mask: u32,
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
        fn PostQuitMessage(code: i32);
        fn DestroyWindow(window: Hwnd) -> i32;
        fn BeginPaint(window: Hwnd, paint: *mut Paint) -> Handle;
        fn EndPaint(window: Hwnd, paint: *const Paint) -> i32;
        fn FillRect(dc: Handle, rect: *const Rect, brush: Handle) -> i32;
        fn DrawTextW(dc: Handle, text: *const u16, len: i32, rect: *mut Rect, format: u32) -> i32;
        fn InvalidateRect(window: Hwnd, rect: *const Rect, erase: i32) -> i32;
        fn SetTimer(window: Hwnd, id: usize, ms: u32, proc: *const c_void) -> usize;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateFontW(
            height: i32,
            width: i32,
            escapement: i32,
            orientation: i32,
            weight: i32,
            italic: u32,
            underline: u32,
            strike: u32,
            charset: u32,
            precision: u32,
            clip: u32,
            quality: u32,
            pitch: u32,
            face: *const u16,
        ) -> Handle;
        fn CreatePen(style: i32, width: i32, color: u32) -> Handle;
        fn CreateSolidBrush(color: u32) -> Handle;
        fn GetStockObject(kind: i32) -> Handle;
        fn SelectObject(dc: Handle, object: Handle) -> Handle;
        fn DeleteObject(object: Handle) -> i32;
        fn Rectangle(dc: Handle, left: i32, top: i32, right: i32, bottom: i32) -> i32;
        fn Ellipse(dc: Handle, left: i32, top: i32, right: i32, bottom: i32) -> i32;
        fn SetBkMode(dc: Handle, mode: i32) -> i32;
    }

    #[link(name = "uxtheme")]
    unsafe extern "system" {
        fn SetWindowThemeAttribute(
            window: Hwnd,
            attribute: i32,
            value: *const c_void,
            size: u32,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> Handle;
    }

    const CLASS: &str = "CKPictureTextDeskWindow";
    const WM_DESTROY: u32 = 0x0002;
    const WM_PAINT: u32 = 0x000F;
    const WM_TIMER: u32 = 0x0113;
    const CLICKS: [u32; 8] = [
        0x0201, 0x0204, 0x0207, 0x020B, 0x00A1, 0x00A4, 0x00A7, 0x00AB,
    ];
    const KEYS: [u32; 2] = [0x0100, 0x0104];
    const SCROLLS: [u32; 2] = [0x020A, 0x020E];
    const WHITE_BRUSH: i32 = 0;
    const NULL_PEN: i32 = 8;

    /// Each window's handle with the mode it draws.
    static WINDOWS: Mutex<Vec<(usize, Mode)>> = Mutex::new(Vec::new());

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    fn mode_of(window: Hwnd) -> Option<Mode> {
        WINDOWS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .find(|(each, _)| *each == window as usize)
            .map(|(_, mode)| *mode)
    }

    fn redraw_all() {
        for (window, _) in WINDOWS.lock().unwrap_or_else(|p| p.into_inner()).iter() {
            // SAFETY: invalidates one of this process's own live windows.
            unsafe { InvalidateRect(*window as Hwnd, null(), 1) };
        }
    }

    unsafe fn paint(window: Hwnd) {
        // SAFETY: the paint pair brackets drawing into this window's own DC;
        // every GDI object created here is selected out and deleted.
        unsafe {
            let mut paint: Paint = std::mem::zeroed();
            let dc = BeginPaint(window, &mut paint);
            let all = Rect {
                left: 0,
                top: 0,
                right: 4000,
                bottom: 4000,
            };
            FillRect(dc, &all, GetStockObject(WHITE_BRUSH));
            if let Some(label) = mode_of(window).and_then(Mode::label) {
                let pen = CreatePen(0, 2, 0);
                let old_pen = SelectObject(dc, pen);
                let old_brush = SelectObject(dc, GetStockObject(WHITE_BRUSH));
                Rectangle(dc, 140, 118, 380, 182);
                let face = wide("Segoe UI");
                let font = CreateFontW(-28, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
                let old_font = SelectObject(dc, font);
                SetBkMode(dc, 1);
                let text = wide(label);
                let mut area = Rect {
                    left: 140,
                    top: 118,
                    right: 380,
                    bottom: 182,
                };
                DrawTextW(dc, text.as_ptr(), -1, &mut area, 0x01 | 0x04 | 0x20);
                SelectObject(dc, old_font);
                DeleteObject(font);
                SelectObject(dc, GetStockObject(NULL_PEN));
                // COLORREF is 0x00BBGGRR: red, blue and grey.
                for (row, count) in counts::dots() {
                    let brush = CreateSolidBrush([0x0000_00FF, 0x00FF_0000, 0x0080_8080][row]);
                    SelectObject(dc, brush);
                    for index in 0..count as i32 {
                        let (x, y) = (20 + index * 16, 232 + row as i32 * 18);
                        Ellipse(dc, x, y, x + 10, y + 10);
                    }
                    SelectObject(dc, GetStockObject(WHITE_BRUSH));
                    DeleteObject(brush);
                }
                SelectObject(dc, old_brush);
                SelectObject(dc, old_pen);
                DeleteObject(pen);
            }
            EndPaint(window, &paint);
        }
    }

    unsafe extern "system" fn window_proc(window: Hwnd, message: u32, w: usize, l: isize) -> isize {
        let input = if CLICKS.contains(&message) {
            Some(Input::Click)
        } else if KEYS.contains(&message) {
            Some(Input::Key)
        } else if SCROLLS.contains(&message) {
            Some(Input::Scroll)
        } else {
            None
        };
        if let Some(input) = input {
            counts::record(input);
            redraw_all();
        }
        match message {
            WM_PAINT => {
                // SAFETY: user32 sent WM_PAINT to this window procedure.
                unsafe { paint(window) };
                0
            }
            WM_TIMER => {
                if counts::quit_requested() {
                    let windows: Vec<usize> = WINDOWS
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .iter()
                        .map(|(each, _)| *each)
                        .collect();
                    for each in windows {
                        // SAFETY: destroys only this process's own windows.
                        unsafe { DestroyWindow(each as Hwnd) };
                    }
                }
                0
            }
            WM_DESTROY => {
                let mut windows = WINDOWS.lock().unwrap_or_else(|p| p.into_inner());
                windows.retain(|(each, _)| *each != window as usize);
                if windows.is_empty() {
                    // SAFETY: ends this thread's own message loop.
                    unsafe { PostQuitMessage(0) };
                }
                0
            }
            // SAFETY: forwards the message user32 delivered, unchanged.
            _ => unsafe { DefWindowProcW(window, message, w, l) },
        }
    }

    pub fn run(args: WindowArgs) -> i32 {
        if counts::start(args.state_dir.clone()).is_err() {
            return 2;
        }
        let class = wide(CLASS);
        // SAFETY: every string pointer is terminated and outlives its call;
        // the window procedure is a static function of this module.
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
                background: null_mut(),
                menu: null(),
                name: class.as_ptr(),
            };
            if RegisterClassW(&descriptor) == 0 {
                return 2;
            }
            let mut shown = Vec::new();
            for (index, mode) in args.modes.iter().enumerate() {
                let offset = index as i32 * 40;
                let title = wide(mode.title());
                let window = CreateWindowExW(
                    0,
                    class.as_ptr(),
                    title.as_ptr(),
                    0x00CF_0000, // WS_OVERLAPPEDWINDOW
                    160 + offset,
                    160 + offset,
                    540,
                    340,
                    null_mut(),
                    null_mut(),
                    instance,
                    null_mut(),
                );
                if window.is_null() {
                    return 2;
                }
                WINDOWS
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push((window as usize, *mode));
                // Keep the title out of the drawn caption (WTNCA_NODRAWCAPTION
                // and WTNCA_NODRAWICON); the window text stays the title.
                let options = ThemeOptions { flags: 3, mask: 3 };
                SetWindowThemeAttribute(
                    window,
                    1,
                    (&options as *const ThemeOptions).cast(),
                    std::mem::size_of::<ThemeOptions>() as u32,
                );
                ShowWindow(window, 4); // SW_SHOWNOACTIVATE
                shown.push((*mode, window as usize as u64));
            }
            let Some(&(_, first)) = shown.first() else {
                return 2;
            };
            if SetTimer(first as usize as Hwnd, 1, 200, null()) == 0 {
                return 2;
            }
            let ready = Ready {
                pid: std::process::id(),
                windows: shown,
            };
            if protocol::write_whole(&args.state_dir, protocol::READY_FILE, &ready.text()).is_err()
            {
                return 2;
            }
            let mut message = std::mem::zeroed();
            loop {
                match GetMessageW(&mut message, null_mut(), 0, 0) {
                    -1 => return 2,
                    0 => return 0,
                    _ => {
                        TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
            }
        }
    }
}
