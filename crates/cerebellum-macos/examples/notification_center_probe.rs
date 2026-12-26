//! Measure what macOS keeps over the desktop while a notification stands: the
//! floating windows, how much of Notification Center's window is transparent,
//! and whether a window under the transparent part goes on drawing.
//!
//! It prints numbers, bundle names, and yes or no. It never prints a title,
//! and it never prints or saves a picture. Of Notification Center's window it
//! keeps only how many pixels are transparent. It opens one small window of
//! its own, posts no input and ends by itself within 30 seconds.
//!
//! ```text
//! CK_DESK_PROBE_APPROVED=1 cargo run --locked -p cerebellum-macos \
//!   --features desk-probe --example notification_center_probe
//! ```
//!
//! With `--post-banner` it also asks macOS to show one notification with
//! made-up text. macOS allows that only for a program inside a signed
//! application bundle, and may ask the person for permission first.

#[cfg(target_os = "macos")]
mod mac {
    use std::cell::RefCell;
    use std::panic::AssertUnwindSafe;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use block2::{Block, RcBlock};
    use cerebellum_macos::dock_overlay_probe::{AlphaSample, OverlayWitness};
    use cerebellum_macos::{FloatingWindow, PreparedFrontedVisibility};
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::{msg_send, MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSColor, NSEventMask,
        NSScreen, NSTextField, NSWindow, NSWindowOcclusionState, NSWindowStyleMask,
    };
    use objc2_foundation::{
        NSBundle, NSDate, NSDefaultRunLoopMode, NSError, NSPoint, NSRect, NSSize, NSString,
    };

    #[link(name = "UserNotifications", kind = "framework")]
    extern "C" {}

    const NOTIFICATION_CENTER: &str = "com.apple.notificationcenterui";
    const LIMIT: Duration = Duration::from_secs(28);
    const SAMPLE_WAIT: Duration = Duration::from_secs(2);

    struct Scratch {
        app: Retained<NSApplication>,
        window: Retained<NSWindow>,
        label: Retained<NSTextField>,
        count: RefCell<u64>,
    }

    impl Scratch {
        fn open(mtm: MainThreadMarker) -> Result<Rc<Self>, String> {
            let app = NSApplication::sharedApplication(mtm);
            // An accessory never takes the menu bar or the front.
            app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
            app.finishLaunching();
            let screen = NSScreen::screens(mtm)
                .firstObject()
                .ok_or("no main display")?
                .visibleFrame();
            // Banners stand at the top right, so stay at the left.
            let size = NSSize::new(320.0, 160.0);
            let origin = NSPoint::new(
                (screen.origin.x + 80.0).floor(),
                (screen.origin.y + screen.size.height / 2.0).floor(),
            );
            let mask = NSWindowStyleMask::Borderless;
            // SAFETY: the window is allocated and used only on the main thread.
            let window: Retained<NSWindow> = unsafe {
                msg_send![NSWindow::alloc(mtm), initWithContentRect: NSRect::new(origin, size),
                    styleMask: mask, backing: NSBackingStoreType::Buffered, defer: false]
            };
            // SAFETY: Retained owns the window until the probe ends.
            unsafe { window.setReleasedWhenClosed(false) };
            window.setBackgroundColor(Some(&NSColor::whiteColor()));
            let label = NSTextField::labelWithString(&NSString::from_str("0"), mtm);
            label.setFrame(NSRect::new(
                NSPoint::new(20.0, 60.0),
                NSSize::new(280.0, 40.0),
            ));
            window
                .contentView()
                .ok_or("the window has no content view")?
                .addSubview(&label);
            window.orderFrontRegardless();
            Ok(Rc::new(Self {
                app,
                window,
                label,
                count: RefCell::new(0),
            }))
        }

        /// Handle events for a while and count up in the window.
        fn run_for(&self, time: Duration) {
            let end = Instant::now() + time;
            while Instant::now() < end {
                objc2::rc::autoreleasepool(|_| {
                    // SAFETY: AppKit defines this process-lifetime constant.
                    let mode = unsafe { NSDefaultRunLoopMode };
                    let wait = NSDate::dateWithTimeIntervalSinceNow(0.05);
                    if let Some(event) = self.app.nextEventMatchingMask_untilDate_inMode_dequeue(
                        NSEventMask::Any,
                        Some(&wait),
                        mode,
                        true,
                    ) {
                        self.app.sendEvent(&event);
                    }
                    let mut count = self.count.borrow_mut();
                    *count += 1;
                    self.label
                        .setStringValue(&NSString::from_str(&count.to_string()));
                    self.app.updateWindows();
                });
            }
        }

        fn id(&self) -> Option<u32> {
            u32::try_from(self.window.windowNumber()).ok()
        }

        fn picture(&self) -> Result<Vec<u8>, String> {
            cerebellum_macos::capture_window(self.id().ok_or("no window")?, SAMPLE_WAIT, None)
                .map(|picture| picture.bgra)
                .map_err(|error| error.to_string())
        }
    }

    fn yes(value: bool) -> &'static str {
        if value {
            "yes"
        } else {
            "no"
        }
    }

    /// The bundle names of the running programs, by process.
    fn bundles() -> Vec<(u32, String)> {
        cerebellum_macos::workspace_running_applications()
            .unwrap_or_default()
            .into_iter()
            .map(|app| (app.pid, app.bundle_identifier))
            .collect()
    }

    fn counts(sample: Result<AlphaSample, String>, took: Duration) -> String {
        match sample {
            Ok(sample) => format!(
                "pixels={} not_transparent={} near_opaque={} near_transparent={} took_ms={}",
                sample.total,
                sample.nonzero,
                sample.near_opaque,
                sample.near_transparent,
                took.as_millis(),
            ),
            Err(error) => format!("failed ({error})"),
        }
    }

    fn sample(window: &FloatingWindow, rect: [f64; 4]) -> String {
        let (Some(pid), Some(id), Some(frame)) = (window.pid, window.id, window.frame) else {
            return "failed (incomplete list entry)".into();
        };
        let witness =
            match OverlayWitness::prepare_notification_window((pid, id, window.layer), frame, rect)
            {
                Ok(witness) => witness,
                Err(error) => return format!("failed ({error})"),
            };
        let began = Instant::now();
        let sample = witness.sample(began + SAMPLE_WAIT, Arc::new(|| true));
        counts(sample, began.elapsed())
    }

    fn report(state: &str, scratch: &Scratch) {
        println!("== {state}");
        println!("displays={:?}", cerebellum_macos::display_frames());
        let bundles = bundles();
        let bundle = |pid: Option<u32>| {
            bundles
                .iter()
                .find(|(of, _)| Some(*of) == pid)
                .map_or("unknown", |(_, bundle)| bundle)
        };
        for name in ["com.apple.dock", NOTIFICATION_CENTER] {
            let processes = bundles.iter().filter(|(_, bundle)| bundle == name).count();
            println!("processes of {name}: {processes}");
        }
        let offered = cerebellum_macos::enumerate_windows(SAMPLE_WAIT);
        if let Err(error) = &offered {
            println!("ScreenCaptureKit lists windows: no ({error})");
        }
        let offered = offered.unwrap_or_default();
        let Some(windows) = cerebellum_macos::floating_windows_for_probe() else {
            println!("window list: unreadable");
            return;
        };
        let own = scratch
            .id()
            .and_then(|id| cerebellum_macos::visible_window_frame(std::process::id(), id));
        println!("own window frame={own:?}");
        for window in &windows {
            let owner = bundle(window.pid);
            println!(
                "floating owner={owner} layer={} alpha={:?} frame={:?}",
                window.layer, window.alpha, window.frame
            );
            if owner != NOTIFICATION_CENTER {
                continue;
            }
            let listed = offered
                .iter()
                .find(|offered| Some(offered.window_id) == window.id);
            println!("  offered by ScreenCaptureKit: {}", yes(listed.is_some()));
            let Some(frame) = window.frame else { continue };
            println!("  whole window: {}", sample(window, frame));
            if let Some(own) = own {
                println!("  over the own window: {}", sample(window, own));
            }
        }
        let visible = scratch
            .window
            .occlusionState()
            .contains(NSWindowOcclusionState::Visible);
        println!("macOS calls the own window visible: {}", yes(visible));
        let first = scratch.picture();
        scratch.run_for(Duration::from_millis(400));
        match (first, scratch.picture()) {
            (Ok(first), Ok(second)) => {
                println!(
                    "the counter moved between two pictures: {}",
                    yes(first != second)
                );
            }
            (Err(error), _) | (_, Err(error)) => println!("own pictures: failed ({error})"),
        }
        check(scratch);
    }

    /// The checks a covered picture goes through, on the own window.
    fn check(scratch: &Scratch) {
        let pid = std::process::id();
        let (Some(id), Some(generation)) = (
            scratch.id(),
            cerebellum_macos::process_start_time_micros(pid),
        ) else {
            return;
        };
        println!(
            "decision without samples: {:?}",
            cerebellum_macos::window_visibility_decision(pid, id)
        );
        let began = Instant::now();
        let mut checks = match PreparedFrontedVisibility::prepare(pid, generation, id) {
            Ok(checks) => checks,
            Err(error) => {
                println!("picture checks: not prepared ({})", error.as_str());
                return;
            }
        };
        let prepared = began.elapsed();
        let open: cerebellum_macos::dock_overlay_probe::WitnessFence = Arc::new(|| true);
        let began = Instant::now();
        let before = checks.sample_before_front(&open);
        let sampled = began.elapsed();
        let (decision, _) = checks.check_before();
        println!(
            "picture checks: prepare_ms={} first_sample_ms={} first={before:?} in_front={decision:?} after={:?}",
            prepared.as_millis(),
            sampled.as_millis(),
            checks.sample_after_restore(&open),
        );
        for exemption in checks.exemptions() {
            println!(
                "looked through {:?}: pixels={}",
                exemption.owner, exemption.sample_count
            );
        }
    }

    /// Ask macOS to show one notification with made-up text.
    fn post_banner(scratch: &Scratch) -> Result<(), String> {
        const WAITING: u8 = 0;
        const GRANTED: u8 = 1;
        // Without a bundle macOS raises an exception instead of answering.
        NSBundle::mainBundle()
            .bundleIdentifier()
            .ok_or("this program is not in an application bundle")?;
        let class = AnyClass::get(c"UNUserNotificationCenter").ok_or("no such framework")?;
        let answer = Arc::new(AtomicU8::new(WAITING));
        let told = answer.clone();
        let handler = RcBlock::new(move |granted: Bool, _: *mut NSError| {
            told.store(
                if granted.as_bool() { GRANTED } else { 2 },
                Ordering::SeqCst,
            );
        });
        // SAFETY: documented calls with their documented argument types; the
        // objects are retained through every call that uses them.
        let center: Retained<AnyObject> = objc2::exception::catch(AssertUnwindSafe(|| unsafe {
            let center: Retained<AnyObject> = msg_send![class, currentNotificationCenter];
            // 4 is UNAuthorizationOptionAlert.
            let _: () = msg_send![&*center, requestAuthorizationWithOptions: 4usize,
                completionHandler: &*handler];
            center
        }))
        .map_err(|_| "macOS refused this program as a sender")?;
        let end = Instant::now() + Duration::from_secs(3);
        while answer.load(Ordering::SeqCst) == WAITING && Instant::now() < end {
            scratch.run_for(Duration::from_millis(100));
        }
        match answer.load(Ordering::SeqCst) {
            GRANTED => {}
            WAITING => return Err("macOS is still asking for permission".into()),
            _ => return Err("macOS did not permit it".into()),
        }
        objc2::exception::catch(AssertUnwindSafe(|| {
            let content = AnyClass::get(c"UNMutableNotificationContent")?;
            let request = AnyClass::get(c"UNNotificationRequest")?;
            // SAFETY: as above; a nil trigger delivers at once, and a nil
            // handler is allowed.
            unsafe {
                let content: Retained<AnyObject> = msg_send![content, new];
                let _: () = msg_send![&*content, setTitle: &*NSString::from_str("Scratch")];
                let _: () = msg_send![&*content, setBody: &*NSString::from_str("Made-up text")];
                let request: Retained<AnyObject> = msg_send![request,
                    requestWithIdentifier: &*NSString::from_str("scratch"),
                    content: &*content,
                    trigger: std::ptr::null::<AnyObject>()];
                let _: () = msg_send![&*center, addNotificationRequest: &*request,
                    withCompletionHandler: None::<&Block<dyn Fn(*mut NSError)>>];
            }
            Some(())
        }))
        .ok()
        .flatten()
        .ok_or_else(|| "macOS refused the notification".into())
    }

    pub(super) fn run() -> Result<(), String> {
        if std::env::var_os("CK_DESK_PROBE_APPROVED").as_deref() != Some("1".as_ref()) {
            return Err("CK_DESK_PROBE_APPROVED=1 is required".into());
        }
        let post = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
            [] => false,
            [flag] if flag == "--post-banner" => true,
            _ => return Err("usage: notification_center_probe [--post-banner]".into()),
        };
        // Ends the probe even if a system call never returns.
        std::thread::spawn(|| {
            std::thread::sleep(LIMIT);
            println!("STOPPED after {} seconds", LIMIT.as_secs());
            std::process::exit(3);
        });
        println!(
            "screen locked={:?} screen recording permitted: {}",
            cerebellum_macos::screen_is_locked(),
            yes(cerebellum_macos::screen_capture_is_permitted())
        );
        let mtm = MainThreadMarker::new().ok_or("AppKit must start on the main thread")?;
        let scratch = Scratch::open(mtm)?;
        scratch.run_for(Duration::from_millis(500));
        report("as found", &scratch);
        if post {
            match post_banner(&scratch) {
                Ok(()) => println!("own notification posted: yes"),
                Err(error) => println!("own notification posted: no ({error})"),
            }
            scratch.run_for(Duration::from_millis(1_500));
            report("after asking for a banner", &scratch);
        }
        scratch.window.close();
        println!("DONE");
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn main() {
    if let Err(error) = mac::run() {
        eprintln!("REFUSED: {error}");
        std::process::exit(2);
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("REFUSED: macOS is required");
    std::process::exit(2);
}
