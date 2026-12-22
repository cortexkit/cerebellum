//! An ordinary opaque window for the unattended desk probe. It reads no pixels
//! and posts no events. The driver writes commands in its private run folder.
//!
//! The driver starts it as an application bundle with `open`: a program started
//! from a remote shell can't bring itself to the front, but macOS activates what
//! `open` launches or opens again.

#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Activate,
    Uncover,
    Cover,
    /// Take the front back from the application with this process ID.
    Reclaim(i32),
    Quit,
}

#[cfg(any(target_os = "macos", test))]
fn command(line: &str) -> Option<(u32, Action)> {
    let (id, action) = line.trim_end().split_once(' ')?;
    let action = match action {
        "activate" => Action::Activate,
        "uncover" => Action::Uncover,
        "cover" => Action::Cover,
        "quit" => Action::Quit,
        _ => Action::Reclaim(
            action
                .strip_prefix("reclaim ")?
                .parse()
                .ok()
                .filter(|&pid| pid > 0)?,
        ),
    };
    Some((id.parse().ok()?, action))
}

#[cfg(target_os = "macos")]
mod mac {
    use super::{command, Action};
    use objc2::{msg_send, rc::Retained, ClassType, MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSColor, NSEventMask,
        NSRunningApplication, NSScreen, NSWindow, NSWindowAnimationBehavior, NSWindowSharingType,
        NSWindowStyleMask, NSWorkspace,
    };
    use objc2_foundation::{NSDate, NSDefaultRunLoopMode, NSRect};
    use std::{fs, os::unix::fs::MetadataExt, path::Path, time::Duration, time::Instant};

    const ROOT: &str = "/tmp/cereb-desk";

    fn check_session() -> Result<(), String> {
        use cerebellum_macos::{console_user_id, effective_user_id, screen_is_locked};
        if console_user_id().ok().flatten() != Some(effective_user_id())
            || screen_is_locked() != Some(false)
        {
            return Err("the signed-in user's desktop is locked or unavailable".into());
        }
        if cerebellum_macos::workspace_running_applications()?
            .iter()
            .any(|app| app.bundle_identifier == "com.apple.TextEdit")
        {
            return Err("TextEdit is already running; nothing was opened or closed".into());
        }
        Ok(())
    }

    fn private_directory(path: &Path) -> bool {
        fs::symlink_metadata(path).is_ok_and(|m| {
            m.is_dir()
                && m.uid() == cerebellum_macos::effective_user_id()
                && m.mode() & 0o7777 == 0o700
        })
    }

    fn uncovered_frame(mut frame: NSRect) -> NSRect {
        // Keep a visible window in the upper-left corner so AppKit does not
        // hand the front to another app while the scratch window is exposed.
        let height = frame.size.height.min(64.0);
        frame.origin.y += frame.size.height - height;
        frame.size.width = frame.size.width.min(64.0);
        frame.size.height = height;
        frame
    }

    fn cover_loop(run_dir: &Path) -> Result<(), String> {
        let root = Path::new(ROOT);
        if !private_directory(root) || run_dir.parent() != Some(root) || !private_directory(run_dir)
        {
            return Err(
                "a private run directory directly under /tmp/cereb-desk is required".into(),
            );
        }
        check_session()?;
        let mtm = MainThreadMarker::new().ok_or("AppKit must start on the main thread")?;
        let app = NSApplication::sharedApplication(mtm);
        // An application bundle is a regular application from the start, and then
        // setting the policy again reports false.
        let regular = NSApplicationActivationPolicy::Regular;
        if app.activationPolicy() != regular && !app.setActivationPolicy(regular) {
            return Err("could not start a regular foreground application".into());
        }
        app.finishLaunching();
        // The first NSScreen is the menu-bar display; mainScreen would follow
        // the key window to another display. Use the same display each time.
        let screen = NSScreen::screens(mtm)
            .firstObject()
            .ok_or("no main display")?;
        let frame = screen.visibleFrame();
        // SAFETY: the window is allocated and used only on the main thread.
        let window: Retained<NSWindow> = unsafe {
            msg_send![NSWindow::alloc(mtm), initWithContentRect: frame,
                styleMask: NSWindowStyleMask::Borderless,
                backing: NSBackingStoreType::Buffered, defer: false]
        };
        // SAFETY: Retained owns the window until the driver asks us to close it.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setAnimationBehavior(NSWindowAnimationBehavior::None);
        window.setLevel(0);
        window.setHasShadow(false);
        window.setAlphaValue(1.0);
        window.setOpaque(true);
        window.setBackgroundColor(Some(&NSColor::whiteColor()));
        window.setSharingType(NSWindowSharingType::ReadOnly);

        let file = run_dir.join("cover-command");
        let mut previous = None;
        println!("COVER PID: {}", std::process::id());
        println!("READY start");
        loop {
            pump(&app);
            let Ok(line) = fs::read_to_string(&file) else {
                continue;
            };
            let Some((id, action)) = command(&line) else {
                return Err("invalid cover command".into());
            };
            if previous == Some(id) {
                continue;
            }
            previous = Some(id);
            match action {
                Action::Quit => {
                    window.close();
                    return Ok(());
                }
                Action::Uncover => {
                    window.setFrame_display(uncovered_frame(screen.visibleFrame()), true)
                }
                Action::Cover | Action::Activate | Action::Reclaim(_) => {
                    window.setFrame_display(screen.visibleFrame(), true);
                    window.orderFrontRegardless();
                }
            }
            if action == Action::Activate {
                // The driver opens this application again right after writing
                // the command. That is what activates it; asking here as well
                // only helps where macOS allows it.
                #[allow(deprecated)]
                app.activateIgnoringOtherApps(true);
                let deadline = Instant::now() + Duration::from_secs(5);
                while !app.isActive() && Instant::now() < deadline {
                    pump(&app);
                }
                if !app.isActive() {
                    return Err("the cover window's app did not become active".into());
                }
                // A window that another application left open could lie over the
                // scratch window while this cover is small.
                NSWorkspace::sharedWorkspace().hideOtherApplications();
            }
            if let Action::Reclaim(pid) = action {
                reclaim_front(&app, pid)?;
                window.orderFrontRegardless();
            }
            println!("READY {id}");
        }
    }

    /// macOS ignores a background program that asks for the front while another
    /// application holds it. Hiding that application makes macOS pass the front
    /// to the next visible one, and showing it again doesn't take the front.
    fn reclaim_front(app: &NSApplication, pid: i32) -> Result<(), String> {
        // SAFETY: the class method takes a process ID and returns an object or nil.
        let other: Option<Retained<NSRunningApplication>> = unsafe {
            msg_send![NSRunningApplication::class(), runningApplicationWithProcessIdentifier: pid]
        };
        let other = other.ok_or("the application in front has ended")?;
        let deadline = Instant::now() + Duration::from_secs(4);
        other.hide();
        while !app.isActive() && Instant::now() < deadline {
            pump(app);
        }
        other.unhide();
        while other.isHidden() && Instant::now() < deadline {
            pump(app);
        }
        if app.isActive() && !other.isHidden() {
            Ok(())
        } else {
            Err("could not take the front back from the scratch application".into())
        }
    }

    /// Wait up to 50 ms for an event and handle it. Running the run loop alone
    /// isn't enough: AppKit learns that the application became active from an
    /// event that has to be sent.
    fn pump(app: &NSApplication) {
        objc2::rc::autoreleasepool(|_| {
            // SAFETY: AppKit defines this process-lifetime run-loop mode constant.
            let mode = unsafe { NSDefaultRunLoopMode };
            let deadline = NSDate::dateWithTimeIntervalSinceNow(0.05);
            if let Some(event) = app.nextEventMatchingMask_untilDate_inMode_dequeue(
                NSEventMask::Any,
                Some(&deadline),
                mode,
                true,
            ) {
                app.sendEvent(&event);
                app.updateWindows();
            }
        });
    }

    pub(super) fn run() -> Result<(), String> {
        if std::env::var_os("CK_DESK_PROBE_APPROVED").as_deref() != Some("1".as_ref()) {
            return Err("CK_DESK_PROBE_APPROVED=1 is required".into());
        }
        let arguments: Vec<_> = std::env::args_os().skip(1).collect();
        match arguments.as_slice() {
            [flag] if flag == "--check-session" => check_session(),
            [flag, pid] if flag == "--check-front" => {
                let expected = pid
                    .to_str()
                    .and_then(|pid| pid.parse::<i32>().ok())
                    .filter(|&pid| pid > 0)
                    .ok_or("invalid front PID")?;
                match cerebellum_macos::frontmost_process_id() {
                    Some(front) if front == expected => Ok(()),
                    front => Err(format!("expected front PID {expected}, found {front:?}")),
                }
            }
            [directory] => cover_loop(Path::new(directory)),
            _ => Err(
                "usage: desk_cover_window <run folder> | --check-session | --check-front <pid>"
                    .into(),
            ),
        }
    }

    #[cfg(test)]
    #[test]
    fn uncover_leaves_a_visible_corner_on_the_same_display() {
        use objc2_foundation::{NSPoint, NSSize};
        let display = NSRect::new(NSPoint::new(-1440.0, 40.0), NSSize::new(1440.0, 860.0));
        assert_eq!(
            uncovered_frame(display),
            NSRect::new(NSPoint::new(-1440.0, 836.0), NSSize::new(64.0, 64.0))
        );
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
    eprintln!("REFUSED: macOS desk required");
    std::process::exit(2);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_requires_a_sequence_and_a_known_action() {
        for (verb, action) in [
            ("activate", Action::Activate),
            ("uncover", Action::Uncover),
            ("cover", Action::Cover),
            ("quit", Action::Quit),
            ("reclaim 123", Action::Reclaim(123)),
        ] {
            assert_eq!(command(&format!("9 {verb}\n")), Some((9, action)));
        }
        for invalid in [
            "quit",
            "x quit",
            "4 terminate",
            "1 quit now",
            "-1 quit",
            "1 reclaim",
            "1 reclaim 0",
            "1 reclaim -5",
            "1 reclaim 5 6",
        ] {
            assert_eq!(command(invalid), None, "{invalid}");
        }
    }
}
