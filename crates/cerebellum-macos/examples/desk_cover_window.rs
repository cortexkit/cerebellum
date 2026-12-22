//! An ordinary opaque window for the unattended desk probe. It reads no pixels
//! and posts no events. The driver writes commands in its private run folder.

#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Activate,
    Uncover,
    Cover,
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
        _ => return None,
    };
    Some((id.parse().ok()?, action))
}

#[cfg(target_os = "macos")]
mod mac {
    use super::{command, Action};
    use objc2::{msg_send, rc::Retained, MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSColor, NSScreen,
        NSWindow, NSWindowAnimationBehavior, NSWindowSharingType, NSWindowStyleMask,
    };
    use objc2_foundation::{NSDate, NSDefaultRunLoopMode, NSRunLoop};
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
        if !app.setActivationPolicy(NSApplicationActivationPolicy::Regular) {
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
        println!("READY start");
        loop {
            pump();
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
                Action::Uncover => window.orderOut(None),
                Action::Cover | Action::Activate => {
                    window.setFrame_display(screen.visibleFrame(), true);
                    window.orderFrontRegardless();
                }
            }
            if action == Action::Activate {
                // There is no foreground shell application to yield to us in
                // a remote session. Ask AppKit to activate only this program.
                #[allow(deprecated)]
                app.activateIgnoringOtherApps(true);
                let deadline = Instant::now() + Duration::from_secs(3);
                while !app.isActive() && Instant::now() < deadline {
                    pump();
                }
                if !app.isActive() {
                    return Err("the cover window's app did not become active".into());
                }
            }
            println!("READY {id}");
        }
    }

    fn pump() {
        let tick = Duration::from_millis(50);
        // SAFETY: AppKit defines this process-lifetime run-loop mode constant.
        if !NSRunLoop::currentRunLoop().runMode_beforeDate(
            unsafe { NSDefaultRunLoopMode },
            &NSDate::dateWithTimeIntervalSinceNow(tick.as_secs_f64()),
        ) {
            std::thread::sleep(tick);
        }
    }

    pub(super) fn run() -> Result<(), String> {
        if std::env::var_os("CK_DESK_PROBE_APPROVED").as_deref() != Some("1".as_ref()) {
            return Err("CK_DESK_PROBE_APPROVED=1 is required".into());
        }
        let arguments: Vec<_> = std::env::args_os().skip(1).collect();
        match arguments.as_slice() {
            [flag] if flag == "--check-session" => check_session(),
            [directory] => cover_loop(Path::new(directory)),
            _ => Err("usage: desk_cover_window <run folder> | --check-session".into()),
        }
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
        ] {
            assert_eq!(command(&format!("9 {verb}\n")), Some((9, action)));
        }
        for invalid in ["quit", "x quit", "4 terminate", "1 quit now", "-1 quit"] {
            assert_eq!(command(invalid), None, "{invalid}");
        }
    }
}
