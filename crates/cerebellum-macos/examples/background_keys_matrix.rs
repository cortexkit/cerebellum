//! Compare delivery of Down Arrow to a background TextEdit document and a
//! background WKWebView list. Each route gets a fresh scratch window so a late
//! event from one route cannot affect the next route's readback.
//!
//! Requires CK_DESK_PROBE_APPROVED=1, CK_DESK_PROBE_KEYBOARD_AUTH=1 for the
//! authenticated route, and a private XDG_DATA_HOME under /tmp/cereb-desk.
//! The probe writes its results only to /tmp/cereb-desk/run-*.log.

#[cfg(not(target_os = "macos"))]
fn main() {
    std::process::exit(2);
}

#[cfg(target_os = "macos")]
fn main() {
    std::process::exit(probe::run());
}

#[cfg(any(target_os = "macos", test))]
fn stayed_in_background(target: i32, samples: &[Option<i32>]) -> bool {
    !samples.is_empty()
        && samples
            .iter()
            .all(|sample| sample.is_some_and(|pid| pid != target))
}

#[cfg(test)]
mod tests {
    use super::stayed_in_background;

    #[test]
    fn a_run_where_the_target_never_fronted_is_kept() {
        assert!(stayed_in_background(99, &[Some(10), Some(20), Some(10)]));
    }

    #[test]
    fn a_run_where_the_target_fronted_is_discarded() {
        assert!(!stayed_in_background(99, &[Some(10), Some(99), Some(10)]));
    }

    #[test]
    fn a_gap_in_frontmost_readings_is_not_background_evidence() {
        assert!(!stayed_in_background(99, &[Some(10), None, Some(10)]));
        assert!(!stayed_in_background(99, &[]));
    }
}

#[cfg(target_os = "macos")]
mod probe {
    use std::fs::{self, DirBuilder, File, OpenOptions};
    use std::io::{self, Write};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
    use std::path::{Component, Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use block2::RcBlock;
    use cerebellum_macos as mac;
    use objc2::msg_send;
    use objc2::rc::{autoreleasepool, Retained};
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2::ClassType;
    use objc2_app_kit::NSRunningApplication;
    use objc2_core_foundation::{CFArray, CFRetained, CFString, CFType};
    use objc2_core_graphics::{CGEvent, CGEventFlags, CGEventSource, CGEventSourceStateID};
    use objc2_foundation::{NSArray, NSError, NSString, NSURL};

    const ROOT: &str = "/tmp/cereb-desk";
    const TEXT: &str = "scratch row one\nscratch row two\nscratch row three";
    const START_WAIT: Duration = Duration::from_secs(8);
    const SETTLE: Duration = Duration::from_millis(800);
    const SAMPLE: Duration = Duration::from_millis(20);
    const DOWN_ARROW: u16 = 125;

    #[derive(Debug, Clone, Copy)]
    enum Route {
        PublicPerPid,
        PrivatePlain,
        PrivateAuth,
    }

    impl Route {
        fn available(self) -> bool {
            match self {
                Self::PublicPerPid => true,
                Self::PrivatePlain => mac::skylight_available(),
                Self::PrivateAuth => mac::skylight_available() && mac::keyboard_auth_available(),
            }
        }
    }

    pub(super) fn run() -> i32 {
        if std::env::var("CK_DESK_PROBE_APPROVED").as_deref() != Ok("1")
            || std::env::args_os().len() != 1
        {
            return 2;
        }
        let Some(data_home) = scratch_home() else {
            return 2;
        };
        let Ok(elapsed) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            return 2;
        };
        let id = format!("{}-{}", std::process::id(), elapsed.as_nanos());
        let Ok(mut log) = new_file(&Path::new(ROOT).join(format!("run-{id}.log"))) else {
            return 2;
        };
        match matrix(&data_home.join(format!("keys-{id}")), &id, &mut log) {
            Ok(true) => 0,
            Ok(false) => 2,
            Err(error) => {
                let _ = writeln!(log, "unmeasurable: {error}");
                2
            }
        }
    }

    fn scratch_home() -> Option<PathBuf> {
        extern "C" {
            fn geteuid() -> u32;
        }
        // SAFETY: this process's effective uid; no arguments or pointers.
        let uid = unsafe { geteuid() };
        let path = PathBuf::from(std::env::var_os("XDG_DATA_HOME")?);
        let suffix = path
            .strip_prefix(ROOT)
            .or_else(|_| path.strip_prefix("/private/tmp/cereb-desk"))
            .ok()?;
        if suffix.as_os_str().is_empty() {
            return None;
        }
        let private = |p: &Path| {
            fs::symlink_metadata(p)
                .is_ok_and(|m| m.is_dir() && m.uid() == uid && m.mode() & 0o7777 == 0o700)
        };
        let mut current = PathBuf::from(ROOT);
        if !private(&current) {
            return None;
        }
        for component in suffix.components() {
            let Component::Normal(name) = component else {
                return None;
            };
            current.push(name);
            if !private(&current) {
                return None;
            }
        }
        current.canonicalize().ok()
    }

    fn new_dir(path: &Path) -> io::Result<()> {
        DirBuilder::new().mode(0o700).create(path)
    }

    fn new_file(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
    }

    fn matrix(root: &Path, id: &str, log: &mut File) -> Result<bool, Box<dyn std::error::Error>> {
        if !mac::accessibility_is_permitted()
            || !mac::pointer_probe_posting_permitted()
            || mac::screen_is_locked() != Some(false)
        {
            return Err(
                "unlocked screen, Accessibility and per-PID posting permission required".into(),
            );
        }
        new_dir(root)?;
        let swift = build_fixture(root, log)?;
        writeln!(
            log,
            "private post available={} private auth enabled and available={}",
            mac::skylight_available(),
            mac::keyboard_auth_available()
        )?;
        let mut complete = true;
        for (i, route) in [Route::PublicPerPid, Route::PrivatePlain, Route::PrivateAuth]
            .into_iter()
            .enumerate()
        {
            if !route.available() {
                writeln!(
                    log,
                    "TextEdit {route:?}: not tested (route unavailable or not enabled)"
                )?;
                writeln!(
                    log,
                    "WKWebView {route:?}: not tested (route unavailable or not enabled)"
                )?;
                if matches!(route, Route::PrivateAuth) {
                    complete = false;
                }
                continue;
            }
            let dir = root.join(format!("route-{i}"));
            new_dir(&dir)?;
            let doc = dir.join(format!("Scratch-{id}-{i}.txt"));
            new_file(&doc)?.write_all(TEXT.as_bytes())?;
            let textedit = Path::new("/System/Applications/TextEdit.app");
            let text = attempt(
                "TextEdit",
                route,
                launch(textedit, "TextEdit", Some(&doc)),
                Readback::TextEdit(&doc),
                log,
            )?;
            complete &= text;

            let (app, state) = bundle_fixture(
                &dir,
                &swift,
                &format!("dev.cortexkit.keys-probe.p{id}.r{i}"),
            )?;
            let web = attempt(
                "WKWebView",
                route,
                launch(&app, "Probe", None),
                Readback::Web(&state),
                log,
            )?;
            complete &= web;
        }
        Ok(complete)
    }

    struct Process {
        pid: i32,
        started: u64,
        executable: PathBuf,
        app: Retained<NSRunningApplication>,
    }

    impl Process {
        fn same_process(&self) -> bool {
            let pid = self.pid as u32;
            mac::process_start_time_micros(pid) == Some(self.started)
                && mac::process_executable_path(pid)
                    .ok()
                    .flatten()
                    .and_then(|path| path.canonicalize().ok())
                    .as_ref()
                    == Some(&self.executable)
                && mac::process_start_time_micros(pid) == Some(self.started)
        }

        fn owns_window(&self, evidence: &Readback<'_>) -> bool {
            self.same_process()
                && match evidence {
                    Readback::TextEdit(doc) => only_document_is(self.pid, doc),
                    // This freshly built executable can open only its own list.
                    Readback::Web(_) => true,
                }
        }

        fn close(&self, evidence: &Readback<'_>) -> bool {
            let exited = || match mac::process_start_time(self.pid as u32) {
                mac::ProcessStartTime::NoSuchProcess => Some(()),
                mac::ProcessStartTime::Started(started) if started != self.started => Some(()),
                _ => None,
            };
            if exited().is_some() {
                return true;
            }
            if !self.owns_window(evidence) || !self.app.terminate() {
                return false;
            }
            wait_for(exited).is_some()
        }
    }

    fn launch(bundle: &Path, binary: &str, document: Option<&Path>) -> Result<Process, String> {
        let before =
            mac::all_process_ids().map_err(|_| "could not read process IDs before launch")?;
        let executable = bundle
            .join("Contents/MacOS")
            .join(binary)
            .canonicalize()
            .map_err(|error| format!("scratch executable is unavailable: {error}"))?;
        let url = file_url(bundle).ok_or("app path is not a file URL")?;
        let docs = document
            .map(|doc| file_url(doc).ok_or("document path is not a file URL"))
            .transpose()?;
        let (tx, rx) = mpsc::sync_channel(1);
        autoreleasepool(|_| {
            let workspace = AnyClass::get(c"NSWorkspace").ok_or("NSWorkspace is unavailable")?;
            let configuration = AnyClass::get(c"NSWorkspaceOpenConfiguration")
                .ok_or("NSWorkspace launch configuration is unavailable")?;
            let options = NSArray::from_retained_slice(&[
                NSString::from_str("-ApplePersistenceIgnoreState"),
                NSString::from_str("YES"),
                NSString::from_str("-NSQuitAlwaysKeepsWindows"),
                NSString::from_str("NO"),
            ]);
            let completion =
                RcBlock::new(move |app: *mut NSRunningApplication, error: *mut NSError| {
                    // SAFETY: the completion block receives an app pointer valid during this
                    // call. The documented accessor returns a pid_t, not an object.
                    let pid = unsafe { app.as_ref() }
                        .filter(|_| error.is_null())
                        .map(|app| unsafe { msg_send![app, processIdentifier] });
                    let _ = tx.send(pid);
                });
            // SAFETY: these are AppKit's NSWorkspace and NSWorkspaceOpenConfiguration APIs.
            // The completion sends only a pid across threads, and LaunchServices copies the block.
            unsafe {
                let workspace: Retained<AnyObject> = msg_send![workspace, sharedWorkspace];
                let config: Retained<AnyObject> = msg_send![configuration, configuration];
                let _: () = msg_send![&*config, setActivates: false];
                let _: () = msg_send![&*config, setCreatesNewApplicationInstance: true];
                let _: () = msg_send![&*config, setAllowsRunningApplicationSubstitution: false];
                let _: () = msg_send![&*config, setAddsToRecentItems: false];
                let _: () = msg_send![&*config, setPromptsUserIfNeeded: false];
                let _: () = msg_send![&*config, setArguments: &*options];
                if let Some(doc) = docs {
                    let docs = NSArray::from_retained_slice(&[doc]);
                    let _: () = msg_send![&*workspace, openURLs: &*docs, withApplicationAtURL: &*url, configuration: &*config, completionHandler: &*completion];
                } else {
                    let _: () = msg_send![&*workspace, openApplicationAtURL: &*url, configuration: &*config, completionHandler: &*completion];
                }
            }
            Ok::<_, &str>(())
        })?;
        let pid: i32 = rx
            .recv_timeout(START_WAIT)
            .ok()
            .flatten()
            .filter(|&pid| pid > 0)
            .ok_or("LaunchServices did not return a scratch PID")?;
        if before.contains(&(pid as u32)) {
            return Err("LaunchServices returned an existing PID; not touching it".into());
        }
        let started = mac::process_start_time_micros(pid as u32)
            .ok_or("could not read scratch process start")?;
        // SAFETY: this documented AppKit class method takes a pid_t and returns
        // nil or an application reference, retained here for cleanup.
        let app: Option<Retained<NSRunningApplication>> = unsafe {
            msg_send![NSRunningApplication::class(), runningApplicationWithProcessIdentifier: pid]
        };
        let app = app.ok_or("could not find the launched application")?;
        let process = Process {
            pid,
            started,
            executable,
            app,
        };
        if !process.same_process() {
            return Err("launched PID did not prove the expected scratch executable".into());
        }
        Ok(process)
    }

    fn file_url(path: &Path) -> Option<Retained<NSURL>> {
        Some(NSURL::fileURLWithPath(&NSString::from_str(path.to_str()?)))
    }

    fn wait_for<T>(mut read: impl FnMut() -> Option<T>) -> Option<T> {
        let deadline = Instant::now() + START_WAIT;
        loop {
            if let Some(result) = read() {
                return Some(result);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(SAMPLE);
        }
    }

    enum Readback<'a> {
        TextEdit(&'a Path),
        Web(&'a Path),
    }

    impl Readback<'_> {
        fn reading(&self, process: &Process, prepare: bool) -> Option<usize> {
            if !process.owns_window(self) {
                return None;
            }
            match self {
                Self::Web(state) => fs::read_to_string(state).ok()?.lines().last()?.parse().ok(),
                Self::TextEdit(_) => {
                    let element = mac::focused_element(process.pid as u32).ok()??;
                    let element_window = mac::cursor_element_window(&element)?;
                    let (window, _) = mac::focused_window(process.pid as u32).ok()??;
                    if !window.same_element(&element_window)
                        || mac::element_text_value(&element).ok()?? != TEXT
                    {
                        return None;
                    }
                    if prepare && mac::element_selected_range(&element).ok()? != Some((0, 0)) {
                        if !process.owns_window(self) || !background(process.pid) {
                            return None;
                        }
                        mac::select_element_range(&element, (0, 0)).ok()?;
                    }
                    let (start, length) = mac::element_selected_range(&element).ok()??;
                    (length == 0).then_some(start)
                }
            }
        }
    }

    fn background(pid: i32) -> bool {
        super::stayed_in_background(pid, &[mac::frontmost_process_id()])
            && mac::screen_is_locked() == Some(false)
    }

    fn attempt(
        name: &str,
        route: Route,
        process: Result<Process, String>,
        evidence: Readback<'_>,
        log: &mut File,
    ) -> io::Result<bool> {
        let process = match process {
            Ok(process) => process,
            Err(error) => {
                writeln!(log, "{name} {route:?}: not tested ({error})")?;
                return Ok(false);
            }
        };
        let report = measure(&process, route, &evidence);
        let closed = process.close(&evidence);
        let pid = process.pid;
        writeln!(
            log,
            "{name} {route:?} pid={pid}: {report:?}; scratch app closed={closed}"
        )?;
        Ok(report.is_ok() && closed)
    }

    fn measure(
        process: &Process,
        route: Route,
        evidence: &Readback<'_>,
    ) -> Result<&'static str, String> {
        let done = AtomicBool::new(false);
        let pid = process.pid;
        let remained_background = AtomicBool::new(background(pid));
        thread::scope(|scope| {
            let watcher = scope.spawn(|| {
                while !done.load(Ordering::Acquire) {
                    if !background(pid) {
                        remained_background.store(false, Ordering::Release);
                    }
                    thread::sleep(SAMPLE);
                }
            });
            let mut last_check = || {
                remained_background.load(Ordering::Acquire)
                    && process.owns_window(evidence)
                    && background(pid)
            };
            let result = (|| {
                let initial =
                    wait_for(|| evidence.reading(process, true).filter(|&value| value == 0));
                if initial.is_none() {
                    return Err("no scratch baseline; no events posted".into());
                }
                let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
                    .ok_or("no event source")?;
                let event = |down| {
                    let event = CGEvent::new_keyboard_event(Some(&source), DOWN_ARROW, down)
                        .ok_or("could not build Down Arrow")?;
                    CGEvent::set_flags(Some(&event), CGEventFlags::empty());
                    Ok::<_, &str>(event)
                };
                for event in [event(true)?, event(false)?] {
                    if matches!(route, Route::PublicPerPid) {
                        if !last_check() {
                            return Err(
                                "last ownership/background check withheld public post".into()
                            );
                        }
                        let _ = mac::post_event_to_pid(pid, &event);
                    } else {
                        let auth = matches!(route, Route::PrivateAuth);
                        if !last_check() {
                            return Err(
                                "ownership/background check refused private event preparation"
                                    .into(),
                            );
                        }
                        let result =
                            mac::post_single_key_to_pid_after(pid, &event, auth, &mut last_check);
                        if result
                            != (mac::PostResult::Posted {
                                auth_attached: auth,
                            })
                        {
                            return Err(format!(
                                "private post did not return as requested: {result:?}"
                            ));
                        }
                    }
                }
                thread::sleep(SETTLE);
                if !last_check() {
                    return Err(
                        "post returned but scratch ownership/background was not maintained".into(),
                    );
                }
                match evidence.reading(process, false) {
                    Some(0) => Ok("posts returned; no Down Arrow effect observed within 800 ms"),
                    Some(1) if matches!(evidence, Readback::Web(_)) => {
                        Ok("observed delivery: selected row moved from 0 to 1")
                    }
                    Some(caret)
                        if matches!(evidence, Readback::TextEdit(_))
                            && caret > TEXT.find('\n').unwrap_or(TEXT.len()) =>
                    {
                        Ok("observed delivery: TextEdit caret moved to a later line")
                    }
                    _ => {
                        Err("posts returned, but scratch readback was missing or unexpected".into())
                    }
                }
            })();
            done.store(true, Ordering::Release);
            if watcher.join().is_err()
                || !remained_background.load(Ordering::Acquire)
                || !background(pid)
            {
                return Err(
                    "discarded: target fronted, screen locked, or background was unreadable".into(),
                );
            }
            result
        })
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXUIElementCreateApplication(pid: i32) -> *mut CFType;
        fn AXUIElementSetMessagingTimeout(element: *const CFType, timeout: f32) -> i32;
        fn AXUIElementCopyAttributeValue(
            element: *const CFType,
            attribute: *const CFString,
            output: *mut *mut CFType,
        ) -> i32;
    }

    fn ax_attribute(element: &CFType, name: &'static str) -> Option<CFRetained<CFType>> {
        let name = CFString::from_static_str(name);
        let mut output = std::ptr::null_mut();
        // SAFETY: the live AX element and attribute remain retained for the call.
        if unsafe { AXUIElementCopyAttributeValue(element, &*name, &mut output) } != 0 {
            return None;
        }
        // SAFETY: the successful Copy call transferred ownership.
        std::ptr::NonNull::new(output).map(|p| unsafe { CFRetained::from_raw(p) })
    }

    fn textedit_document_matches(pid: i32, doc: &Path) -> Option<bool> {
        // SAFETY: this creates a retained AX element for the supplied PID.
        let app = std::ptr::NonNull::new(unsafe { AXUIElementCreateApplication(pid) })?;
        // SAFETY: app came from the Create call above and is retained for these reads.
        let app = unsafe { CFRetained::from_raw(app) };
        // SAFETY: this sets the messaging timeout on our retained application element.
        if unsafe { AXUIElementSetMessagingTimeout(&*app, 0.3) } != 0 {
            return None;
        }
        let windows = ax_attribute(&app, "AXWindows")?
            .downcast::<CFArray>()
            .ok()?;
        // SAFETY: AXWindows is an array of Core Foundation AX window references.
        let windows: &CFArray<CFType> = unsafe { windows.cast_unchecked() };
        if windows.len() != 1 {
            return Some(false);
        }
        let window = windows.get(0)?;
        let document = ax_attribute(&window, "AXDocument")?;
        let actual = document.downcast_ref::<CFString>()?.to_string();
        let expected = file_url(doc)?.absoluteString()?.to_string();
        Some(actual == expected)
    }

    fn only_document_is(pid: i32, doc: &Path) -> bool {
        textedit_document_matches(pid, doc) == Some(true)
    }

    fn build_fixture(root: &Path, log: &File) -> io::Result<PathBuf> {
        let source = root.join("Fixture.swift");
        new_file(&source)?.write_all(SWIFT.as_bytes())?;
        let executable = root.join("Probe");
        let status = Command::new("/usr/bin/xcrun")
            .args([
                "swiftc",
                "-framework",
                "AppKit",
                "-framework",
                "WebKit",
                "-module-cache-path",
            ])
            .arg(root.join("swift-cache"))
            .arg(&source)
            .arg("-o")
            .arg(&executable)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log.try_clone()?))
            .status()?;
        if !status.success() {
            return Err(io::Error::other(
                "could not build the scratch WKWebView fixture",
            ));
        }
        Ok(executable)
    }

    fn bundle_fixture(
        dir: &Path,
        executable: &Path,
        bundle_id: &str,
    ) -> io::Result<(PathBuf, PathBuf)> {
        let app = dir.join("List.app");
        let contents = app.join("Contents");
        let macos = contents.join("MacOS");
        for path in [&app, &contents, &macos] {
            new_dir(path)?;
        }
        fs::copy(executable, macos.join("Probe"))?;
        let mut plist = new_file(&contents.join("Info.plist"))?;
        write!(
            plist,
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>Probe</string>
<key>CFBundleIdentifier</key><string>{bundle_id}</string>
<key>CFBundleName</key><string>Scratch WKWebView Keys</string>
<key>CFBundlePackageType</key><string>APPL</string>
</dict></plist>"#
        )?;
        let state = dir.join("row.txt");
        new_file(&state)?;
        Ok((app, state))
    }

    const SWIFT: &str = r###"
import AppKit
import WebKit

final class Fixture: NSObject, NSApplicationDelegate, WKNavigationDelegate, WKScriptMessageHandler {
    private var window: NSWindow?
    private var state: FileHandle?

    func applicationDidFinishLaunching(_ notification: Notification) {
        let file = Bundle.main.bundleURL.deletingLastPathComponent().appendingPathComponent("row.txt")
        guard let output = try? FileHandle(forWritingTo: file) else {
            NSApp.terminate(nil)
            return
        }
        state = output

        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        config.userContentController.add(self, name: "row")
        let view = WKWebView(frame: .zero, configuration: config)
        view.navigationDelegate = self

        let window = NSWindow(contentRect: NSRect(x: 80, y: 80, width: 400, height: 240),
                              styleMask: [.titled, .closable], backing: .buffered, defer: false)
        self.window = window
        window.title = "Scratch WKWebView Keys"
        window.isRestorable = false
        window.contentView = view
        window.initialFirstResponder = view
        window.makeFirstResponder(view)
        window.orderBack(nil)
        window.makeKey()
        view.loadHTMLString("""
            <!doctype html>
            <meta charset="utf-8">
            <meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'">
            <title>Scratch WKWebView Keys</title>
            <style>[aria-selected=true] { background: #dce8ff; }</style>
            <ul id="list" role="listbox" tabindex="0" aria-label="Scratch rows">
                <li role="option">Scratch row one</li>
                <li role="option">Scratch row two</li>
                <li role="option">Scratch row three</li>
            </ul>
            <script>
                const list = document.getElementById('list');
                let row = 0;
                function select(index) {
                    row = index;
                    Array.from(list.children).forEach((item, i) => {
                        item.setAttribute('aria-selected', i === row ? 'true' : 'false');
                    });
                    window.webkit.messageHandlers.row.postMessage(row);
                }
                list.addEventListener('keydown', event => {
                    if (event.key !== 'ArrowDown') return;
                    event.preventDefault();
                    select(Math.min(row + 1, list.children.length - 1));
                });
                list.focus();
                if (document.activeElement === list) select(0);
            </script>
            """, baseURL: nil)
    }

    func webView(_ view: WKWebView, decidePolicyFor navigation: WKNavigationAction,
                 decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        decisionHandler(navigation.request.url?.absoluteString == "about:blank" ? .allow : .cancel)
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        guard message.frameInfo.isMainFrame, let row = message.body as? Int, (0...2).contains(row) else { return }
        // Keep the 0600 file the launcher created; do not replace it with a new file.
        try? state?.write(contentsOf: Data("\(row)\n".utf8))
    }
}

let app = NSApplication.shared
let fixture = Fixture()
app.delegate = fixture
app.setActivationPolicy(.regular)
app.run()
"###;
}
