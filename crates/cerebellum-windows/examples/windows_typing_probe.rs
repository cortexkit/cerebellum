//! Opt-in measurement: which text arrives in an app that looks at its keys late.
//!
//! It types into windows of its own, and with `--notepad` also into a Notepad
//! that it starts. It changes the keyboard layout of its own window, and
//! switches Caps Lock on and off again. With `--load` it keeps every processor
//! busy meanwhile. It writes only to its own output.

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    if std::env::var_os("CK_DESK_PROBE_APPROVED").as_deref() != Some(std::ffi::OsStr::new("1")) {
        println!("not run: CK_DESK_PROBE_APPROVED=1 is required");
        return std::process::ExitCode::from(2);
    }
    probe::run()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    println!("this probe runs only on Windows");
    std::process::ExitCode::from(2)
}

#[cfg(windows)]
mod probe {
    use cerebellum_windows::{
        caps_lock_on, child_window_numbers, desktop_window_numbers, foreground_window_number,
        gui_thread_windows, keep_component_system_open, key_character, language_input_methods,
        layout_key, post_input, set_foreground_window, thread_keyboard_layout, window_owner,
        window_routing_facts, RawInputPost,
    };
    use std::process::ExitCode;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{CloseHandle, HWND, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, LoadLibraryW};
    use windows_sys::Win32::System::Threading::{
        OpenThread, ResumeThread, SuspendThread, THREAD_SUSPEND_RESUME,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        ActivateKeyboardLayout, LoadKeyboardLayoutW, SetFocus, HKL, KLF_NOTELLSHELL,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    const TEXT: &str = "Written by a slow computer, 1234";
    const LATE: Duration = Duration::from_millis(200);
    const SETTLE: Duration = Duration::from_millis(700);
    const SLEEP: u32 = WM_APP + 1;
    const USE_LAYOUT: u32 = WM_APP + 2;
    const EM_GETSEL: u32 = 0x00B0;
    const LEFT_SHIFT: u16 = 0xA0;
    const CAPS_LOCK: u16 = 0x14;

    static ASLEEP: AtomicBool = AtomicBool::new(false);
    /// Take every waiting key off the queue before the first is translated, as
    /// an app does that asks for the character later.
    static READ_ALL_FIRST: AtomicBool = AtomicBool::new(false);

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    fn hwnd(number: u32) -> HWND {
        number as usize as HWND
    }

    #[derive(Clone, Copy)]
    struct Field {
        window: u32,
        field: u32,
        thread: u32,
    }

    /// A window with one field, on a thread of its own.
    fn open_field(class: &'static str) -> Field {
        let (send, receive) = mpsc::channel();
        thread::spawn(move || {
            // SAFETY: The names are nul-terminated, and this thread owns both
            // windows and reads its own messages.
            unsafe {
                LoadLibraryW(wide("Msftedit.dll").as_ptr());
                let instance = GetModuleHandleW(null());
                let window = CreateWindowExW(
                    0,
                    wide("STATIC").as_ptr(),
                    wide("Typing probe").as_ptr(),
                    WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                    60,
                    60,
                    700,
                    300,
                    null_mut(),
                    null_mut(),
                    instance,
                    null(),
                );
                let field = CreateWindowExW(
                    0,
                    wide(class).as_ptr(),
                    wide("").as_ptr(),
                    WS_CHILD | WS_VISIBLE | (ES_MULTILINE | ES_AUTOVSCROLL) as u32,
                    0,
                    0,
                    680,
                    250,
                    window,
                    null_mut(),
                    instance,
                    null(),
                );
                assert!(!window.is_null() && !field.is_null(), "{class}");
                SetForegroundWindow(window);
                SetFocus(field);
                let window = window as usize as u32;
                let thread = window_owner(window).unwrap().1;
                let field = field as usize as u32;
                send.send(Field {
                    window,
                    field,
                    thread,
                })
                .unwrap();
                let mut message = MSG::default();
                while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
                    match message.message {
                        SLEEP => {
                            ASLEEP.store(true, SeqCst);
                            thread::sleep(LATE);
                            ASLEEP.store(false, SeqCst);
                            continue;
                        }
                        USE_LAYOUT => {
                            ActivateKeyboardLayout(message.wParam as HKL, 0);
                            continue;
                        }
                        _ => {}
                    }
                    let mut waiting = vec![message];
                    while READ_ALL_FIRST.load(SeqCst)
                        && PeekMessageW(
                            &mut message,
                            null_mut(),
                            WM_KEYFIRST,
                            WM_KEYLAST,
                            PM_REMOVE,
                        ) != 0
                    {
                        waiting.push(message);
                    }
                    for message in waiting {
                        TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
            }
        });
        receive.recv().unwrap()
    }

    fn packet(unit: u16) -> [RawInputPost; 2] {
        [false, true].map(|up| RawInputPost::Unicode { unit, up })
    }

    fn key(key: u16, up: bool) -> RawInputPost {
        RawInputPost::VirtualKey {
            key,
            up,
            extended: false,
        }
    }

    /// Real keys for `text` with Shift where it is needed, or `None` if the layout
    /// lacks one of them.
    fn real_keys(layout: usize, text: &str) -> Option<Vec<RawInputPost>> {
        let mut events = Vec::new();
        let mut shifted = false;
        for unit in text.encode_utf16() {
            let found = layout_key(layout, unit).filter(|found| found.modifiers < 2)?;
            let shift = found.modifiers == 1;
            if shift != shifted {
                events.push(key(LEFT_SHIFT, shifted));
                shifted = shift;
            }
            events.extend([key(found.key.into(), false), key(found.key.into(), true)]);
        }
        if shifted {
            events.push(key(LEFT_SHIFT, true));
        }
        Some(events)
    }

    /// `text` as we type it: runs of keys that need no Shift, and a packet for
    /// each other unit. Each step comes with its length.
    fn steps(layout: usize, text: &str) -> Vec<(u16, Vec<RawInputPost>)> {
        let mut steps: Vec<(u16, Vec<RawInputPost>)> = Vec::new();
        let mut in_run = false;
        for unit in text.encode_utf16() {
            let found = layout_key(layout, unit)
                .filter(|found| found.modifiers == 0)
                .filter(|found| key_character(layout, found.key) == Some(unit));
            let events = match found {
                Some(found) => [false, true].map(|up| key(found.key.into(), up)),
                None => packet(unit),
            };
            match steps.last_mut().filter(|_| in_run && found.is_some()) {
                Some(run) => {
                    run.0 += 1;
                    run.1.extend(events);
                }
                None => steps.push((1, events.to_vec())),
            }
            in_run = found.is_some();
        }
        steps
    }

    fn text_of(field: u32) -> String {
        let mut units = vec![0_u16; 4096];
        // SAFETY: Windows copies at most the stated number of units.
        let length = unsafe {
            SendMessageW(
                hwnd(field),
                WM_GETTEXT,
                units.len(),
                units.as_mut_ptr() as isize,
            )
        };
        String::from_utf16_lossy(&units[..length as usize])
    }

    fn clear(field: u32) {
        let empty = [0_u16];
        // SAFETY: The text is nul-terminated and lives through the call.
        unsafe { SendMessageW(hwnd(field), WM_SETTEXT, 0, empty.as_ptr() as isize) };
    }

    /// Where the selection starts and ends. Works across processes, because the
    /// answer is in the return value.
    fn caret(field: u32) -> (u16, u16) {
        // SAFETY: Null outputs are allowed.
        let both = unsafe { SendMessageW(hwnd(field), EM_GETSEL, 0, 0) } as u32;
        (both as u16, (both >> 16) as u16)
    }

    /// The caret after one more unit, and how long it took to get there.
    fn wait_for_caret(field: u32, at: u16, limit: Duration) -> Option<Duration> {
        let start = Instant::now();
        while start.elapsed() < limit {
            if caret(field) == (at, at) {
                return Some(start.elapsed());
            }
            thread::sleep(Duration::from_millis(1));
        }
        None
    }

    /// Run `send` while the app that owns `field` doesn't look at its keys.
    trait Slow {
        fn while_late(&self, send: &mut dyn FnMut());
    }

    impl Slow for Field {
        fn while_late(&self, send: &mut dyn FnMut()) {
            // SAFETY: The message has no pointers.
            unsafe { PostThreadMessageW(self.thread, SLEEP, 0, 0) };
            let start = Instant::now();
            while !ASLEEP.load(SeqCst) && start.elapsed() < Duration::from_secs(1) {
                thread::yield_now();
            }
            send();
            println!("    sent while asleep: {}", ASLEEP.load(SeqCst));
        }
    }

    /// Another program, of which every thread stands still while the keys come.
    struct Program {
        pid: u32,
    }

    impl Slow for Program {
        fn while_late(&self, send: &mut dyn FnMut()) {
            let mut stopped = Vec::new();
            // SAFETY: Each handle is closed once, and each thread that was
            // stopped goes on.
            unsafe {
                let all = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
                assert_ne!(all, INVALID_HANDLE_VALUE);
                let mut entry = THREADENTRY32 {
                    dwSize: size_of::<THREADENTRY32>() as u32,
                    ..Default::default()
                };
                let mut more = Thread32First(all, &mut entry);
                while more != 0 {
                    if entry.th32OwnerProcessID == self.pid {
                        let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                        if !thread.is_null() {
                            SuspendThread(thread);
                            stopped.push(thread);
                        }
                    }
                    more = Thread32Next(all, &mut entry);
                }
                CloseHandle(all);
            }
            send();
            thread::sleep(LATE);
            println!("    threads stopped: {}", stopped.len());
            for thread in stopped {
                // SAFETY: See above.
                unsafe {
                    ResumeThread(thread);
                    CloseHandle(thread);
                }
            }
        }
    }

    fn in_front(target: Field) -> bool {
        // Windows lets the program that sent the last input choose the window in
        // front. This releases a key that no keyboard has.
        post_input(0, &[key(0xE8, true)]);
        thread::sleep(Duration::from_millis(50));
        set_foreground_window(target.window);
        thread::sleep(Duration::from_millis(150));
        let focus = gui_thread_windows(target.thread)
            .ok()
            .and_then(|at| at.focus);
        let front = foreground_window_number();
        let ready = front == Some(target.window) && focus == Some(target.field);
        if !ready {
            let class = front.and_then(|front| window_routing_facts(front).ok());
            println!(
                "    in front is {front:?} of class {:?}, focus {focus:?}, wanted {} and {}",
                class.map(|facts| facts.class),
                target.window,
                target.field
            );
        }
        ready
    }

    fn verdict(name: &str, how: &str, text: &str, target: Field) {
        thread::sleep(SETTLE);
        let arrived = text_of(target.field);
        println!(
            "| {name} | {how} | {} | {arrived:?} |",
            if arrived == text { "right" } else { "WRONG" }
        );
        clear(target.field);
    }

    fn measure(name: &str, target: Field, slow: &dyn Slow) {
        if !in_front(target) {
            println!("| {name} | not measured: not in front | | |");
            return;
        }
        clear(target.field);
        let packets: Vec<_> = TEXT.encode_utf16().flat_map(packet).collect();
        slow.while_late(&mut || {
            post_input(0, &packets);
        });
        verdict(name, "32 packets in one batch", TEXT, target);

        let layout = thread_keyboard_layout(target.thread);
        match layout.and_then(|layout| real_keys(layout, TEXT)) {
            Some(keys) => {
                slow.while_late(&mut || {
                    post_input(0, &keys);
                });
                verdict(name, "32 real keys in one batch, with Shift", TEXT, target);
            }
            None => println!("| {name} | no real keys on layout {layout:x?} | | |"),
        }
        let plain = "written by a slow computer, 1234";
        if let Some(keys) = layout.and_then(|layout| real_keys(layout, plain)) {
            slow.while_late(&mut || {
                post_input(0, &keys);
            });
            verdict(name, "32 real keys without Shift", plain, target);
        }
        if let Some(layout) = layout {
            for text in [TEXT, "Hello Anna! \u{e4}\u{20ac}@\u{e9} Is it 5?"] {
                let began = Instant::now();
                let mut at = 0;
                let mut late = 0;
                let steps = steps(layout, text);
                for (units, events) in &steps {
                    // The app is late for every step.
                    slow.while_late(&mut || {
                        post_input(0, events);
                    });
                    at += units;
                    if wait_for_caret(target.field, at, Duration::from_secs(2)).is_none() {
                        late += 1;
                    }
                }
                println!(
                    "    {} steps in {:?}, not shown {late}",
                    steps.len(),
                    began.elapsed()
                );
                verdict(name, "in steps, as we type now", text, target);
            }
        }

        // The app is late once, for the first of the packets.
        let mut waits = Vec::new();
        for (index, unit) in TEXT.encode_utf16().enumerate() {
            let mut send = || {
                post_input(0, &packet(unit));
            };
            if index == 0 {
                slow.while_late(&mut send);
            } else {
                send();
            }
            let at = index as u16 + 1;
            waits.push(wait_for_caret(target.field, at, Duration::from_secs(2)));
        }
        waits.sort();
        println!(
            "    waits for the caret: median {:?}, longest {:?}, never came {}",
            waits[waits.len() / 2],
            waits.last().unwrap(),
            waits.iter().filter(|wait| wait.is_none()).count()
        );
        verdict(name, "one packet at a time", TEXT, target);

        // An emoji of two units, a letter with a separate accent, and a family.
        for text in ["\u{1F600}", "x\u{301}", "\u{1F469}\u{200D}\u{1F4BB}"] {
            let mut at = 0;
            let mut steps = Vec::new();
            for unit in text.encode_utf16() {
                at += 1;
                let mut send = || {
                    post_input(0, &packet(unit));
                };
                if at == 1 {
                    slow.while_late(&mut send);
                } else {
                    send();
                }
                let wait = wait_for_caret(target.field, at, Duration::from_millis(600));
                steps.push((format!("{unit:x}"), wait, caret(target.field)));
            }
            println!("    caret after each unit: {steps:?}");
            verdict(name, "one unit at a time", text, target);
            let units: Vec<_> = text.encode_utf16().flat_map(packet).collect();
            slow.while_late(&mut || {
                post_input(0, &units);
            });
            verdict(name, "all units in one batch", text, target);
        }

        // A Tab as a packet and as a key.
        for (how, events) in [
            ("Tab as a packet", packet(9)),
            ("Tab as a key", [key(9, false), key(9, true)]),
        ] {
            post_input(0, &events);
            verdict(name, how, "\t", target);
            in_front(target);
        }
    }

    fn layouts(target: Field) {
        let mut loaded = Vec::new();
        for name in ["00000409", "00000407", "00000411", "00020409"] {
            // SAFETY: The name is nul-terminated.
            let layout = unsafe { LoadKeyboardLayoutW(wide(name).as_ptr(), KLF_NOTELLSHELL) };
            println!("loaded {name}: {:x}", layout as usize);
            loaded.push(layout as usize);
        }
        for layout in loaded.into_iter().filter(|layout| *layout != 0) {
            // SAFETY: The message carries a layout as a number.
            unsafe { PostThreadMessageW(target.thread, USE_LAYOUT, layout, 0) };
            thread::sleep(Duration::from_millis(200));
            let seen = thread_keyboard_layout(target.thread);
            let start = Instant::now();
            let methods = language_input_methods(layout);
            println!(
                "layout {layout:x}: thread says {seen:x?}, input methods {methods:?} ({:?})",
                start.elapsed()
            );
            for character in "aA1!ä€@é^`´'\t\n".chars() {
                let unit = character as u16;
                let found = layout_key(layout, unit);
                let made = found.map(|found| {
                    key_character(layout, found.key).map(|unit| char::from_u32(unit.into()))
                });
                println!("    {character:?}: {found:x?} makes {made:?} without Shift");
            }
            for text in ["aA1!", "zZyY-_", "aA1!äÖ"] {
                if !in_front(target) {
                    println!("    not in front");
                }
                match real_keys(layout, text) {
                    Some(keys) => {
                        post_input(0, &keys);
                        verdict(&format!("layout {layout:x}"), "real keys", text, target);
                    }
                    None => println!("    {text:?} isn't on this layout"),
                }
            }
        }
    }

    fn caps_lock(target: Field) {
        // This thread has asked before, the other one is new.
        let read = || {
            let fresh = thread::spawn(caps_lock_on).join().unwrap();
            (caps_lock_on(), fresh)
        };
        let press = || post_input(0, &[key(CAPS_LOCK, false), key(CAPS_LOCK, true)]);
        println!(
            "in front {}; Caps Lock at first: {:?}",
            in_front(target),
            read()
        );
        press();
        println!("Caps Lock right after a press: {:?}", read());
        thread::sleep(Duration::from_millis(200));
        println!("Caps Lock 200 ms after it: {:?}", read());
        if let Some(keys) =
            thread_keyboard_layout(target.thread).and_then(|layout| real_keys(layout, "aB1"))
        {
            post_input(0, &keys);
            verdict("Caps Lock on", "real keys", "aB1", target);
        }
        press();
        thread::sleep(Duration::from_millis(200));
        println!("Caps Lock after a second press: {:?}", read());
    }

    fn notepad() -> Option<Field> {
        let known = desktop_window_numbers().ok()?;
        // Notepad outlives the probe, and must not keep its output open.
        std::process::Command::new("notepad.exe")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(30) {
            thread::sleep(Duration::from_millis(500));
            for window in desktop_window_numbers().ok()? {
                if known.contains(&window)
                    || !window_routing_facts(window).is_ok_and(|facts| facts.class == "Notepad")
                {
                    continue;
                }
                for field in child_window_numbers(window) {
                    let Ok(facts) = window_routing_facts(field) else {
                        continue;
                    };
                    if ["Edit", "RichEditD2DPT"].contains(&facts.class.as_str()) {
                        println!("Notepad's field is {}", facts.class);
                        thread::sleep(Duration::from_secs(3));
                        return Some(Field {
                            window,
                            field,
                            thread: facts.tid,
                        });
                    }
                }
            }
        }
        None
    }

    pub fn run() -> ExitCode {
        keep_component_system_open().unwrap();
        for (name, language) in [
            ("English", 0x0409),
            ("German", 0x0407),
            ("Japanese", 0x0411),
            ("Chinese", 0x0804),
            ("Korean", 0x0412),
            ("Vietnamese", 0x042A),
            ("Hindi", 0x0439),
        ] {
            println!(
                "input methods switched on for {name}: {:?}",
                language_input_methods(language)
            );
        }
        if std::env::args().any(|arg| arg == "--load") {
            let processors = thread::available_parallelism().map_or(4, usize::from);
            println!("{processors} processors kept busy");
            for _ in 0..processors {
                thread::spawn(|| loop {
                    std::hint::spin_loop();
                });
            }
        }
        println!("| app | sent as | text | arrived |");
        for class in ["EDIT", "RICHEDIT50W"] {
            let target = open_field(class);
            thread::sleep(Duration::from_millis(300));
            measure(class, target, &target);
            READ_ALL_FIRST.store(true, SeqCst);
            measure(&format!("{class}, translates later"), target, &target);
            READ_ALL_FIRST.store(false, SeqCst);
        }
        let target = open_field("EDIT");
        thread::sleep(Duration::from_millis(300));
        caps_lock(target);
        layouts(target);
        if std::env::args().any(|arg| arg == "--notepad") {
            match notepad() {
                Some(target) => {
                    let (pid, _) = window_owner(target.window).unwrap();
                    println!(
                        "Notepad's layout: {:x?}, that of its window: {:x?}",
                        thread_keyboard_layout(target.thread),
                        window_owner(target.window)
                            .ok()
                            .and_then(|(_, thread)| thread_keyboard_layout(thread))
                    );
                    measure("Notepad", target, &Program { pid });
                    caps_lock(target);
                }
                None => println!("| Notepad | no window with a field came | | |"),
            }
        }
        ExitCode::SUCCESS
    }
}
