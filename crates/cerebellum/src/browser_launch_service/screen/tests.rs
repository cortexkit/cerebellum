use super::*;
use std::net::TcpListener;
use std::os::unix::net::UnixListener;

/// A runtime directory with a Wayland server that accepts connections.
struct Desktop {
    directory: PathBuf,
    _server: UnixListener,
}

impl Desktop {
    fn new(case: &str) -> Self {
        let directory = PathBuf::from(format!("/tmp/ck-screen-{case}-{}", std::process::id()));
        cerebellum_core::private_fs::create_dir(&directory).unwrap();
        let _server = UnixListener::bind(directory.join("wayland-0")).unwrap();
        Self { directory, _server }
    }

    fn variables(&self) -> Vec<(OsString, OsString)> {
        vec![
            ("XDG_RUNTIME_DIR".into(), self.directory.clone().into()),
            ("WAYLAND_DISPLAY".into(), "wayland-0".into()),
        ]
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn manager(variables: &[(OsString, OsString)]) -> Environment {
    let text = |value: &OsString| value.to_str().unwrap().to_owned();
    variables
        .iter()
        .map(|(name, value)| (text(name), text(value)))
        .collect()
}

fn pairs(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
    pairs
        .iter()
        .map(|(name, value)| (name.into(), value.into()))
        .collect()
}

fn choose(
    manager: Option<Environment>,
    own: Vec<(OsString, OsString)>,
) -> Option<Vec<(OsString, OsString)>> {
    BrowserScreen::choose(None, std::future::ready(manager), own).map(|screen| screen.variables)
}

/// A listener that never answers, and the `DISPLAY` that leads to it.
fn silent_display() -> (TcpListener, String) {
    loop {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        if let Some(number) = port.checked_sub(6000) {
            return (listener, format!("127.0.0.1:{number}"));
        }
    }
}

fn stale_display() -> String {
    silent_display().1
}

#[test]
fn the_managers_screen_is_used_when_this_process_has_none() {
    let desktop = Desktop::new("manager");
    let own = pairs(&[("XDG_RUNTIME_DIR", "/run/user/1"), ("LANG", "C")]);
    assert_eq!(
        choose(Some(manager(&desktop.variables())), own),
        Some(desktop.variables())
    );
}

/// Both sets open and each has a variable the other lacks. The manager's set
/// must stay as it is, not filled in from this process's older one.
#[test]
fn two_different_screens_are_never_mixed() {
    let (present, old) = (Desktop::new("present"), Desktop::new("old"));
    let mut own = pairs(&[("DISPLAY", ":0"), ("XAUTHORITY", "/old/xauth")]);
    own.extend(old.variables());
    assert_eq!(
        choose(Some(manager(&present.variables())), own),
        Some(present.variables())
    );
}

#[test]
fn our_own_screen_is_used_whole_when_the_managers_cannot_be_opened() {
    let desktop = Desktop::new("fallback");
    for unusable in [
        None,
        Some(manager(&pairs(&[("LANG", "C")]))),
        Some(manager(&pairs(&[
            ("DISPLAY", &stale_display()),
            ("XAUTHORITY", "/manager/xauth"),
        ]))),
    ] {
        assert_eq!(
            choose(unusable, desktop.variables()),
            Some(desktop.variables())
        );
    }
}

#[test]
fn a_manager_that_never_answers_ends_in_time_and_leaves_our_own_screen() {
    let desktop = Desktop::new("slow");
    let started = Instant::now();
    let screen = BrowserScreen::choose(None, std::future::pending(), desktop.variables());
    assert_eq!(
        screen.map(|screen| screen.variables),
        Some(desktop.variables())
    );
    assert!(started.elapsed() >= STEP_LIMIT);
    assert!(started.elapsed() < 5 * STEP_LIMIT);
}

#[test]
fn a_silent_display_server_ends_in_time_and_the_launch_deadline_shortens_it() {
    let (_listener, display) = silent_display();
    let silent = pairs(&[("DISPLAY", &display)]);
    let started = Instant::now();
    assert_eq!(choose(Some(manager(&silent)), silent.clone()), None);
    assert!(started.elapsed() < 6 * STEP_LIMIT);

    let started = Instant::now();
    let screen = BrowserScreen::choose(
        Some(started + Duration::from_millis(50)),
        std::future::pending(),
        silent,
    );
    assert_eq!(screen, None);
    assert!(started.elapsed() < STEP_LIMIT);
}

#[test]
fn without_a_server_there_is_no_screen_whatever_the_variables_say() {
    let stale = pairs(&[("DISPLAY", &stale_display())]);
    let gone = Desktop::new("gone").variables();
    for named in [vec![], pairs(&[("DISPLAY", "")]), stale, gone] {
        assert_eq!(choose(None, named.clone()), None, "{named:?}");
        assert_eq!(choose(Some(manager(&named)), vec![]), None, "{named:?}");
    }
}

/// The probes find the screen from async code too.
#[tokio::test]
async fn a_screen_can_be_found_inside_a_runtime() {
    let desktop = Desktop::new("runtime");
    assert_eq!(choose(None, desktop.variables()), Some(desktop.variables()));
}

#[test]
fn nothing_but_the_screen_reaches_the_browser_from_either_environment() {
    let desktop = Desktop::new("hostile");
    let mut named = pairs(&[
        ("DISPLAY", ":7"),
        ("XAUTHORITY", "/run/user/1000/xauthority"),
    ]);
    named.extend(desktop.variables());
    let mut hostile = named.clone();
    hostile.extend(pairs(&[
        ("HOME", "/home/someone-else"),
        ("LD_PRELOAD", "/tmp/inject.so"),
        ("LD_LIBRARY_PATH", "/tmp/inject"),
        ("GTK_MODULES", "inject"),
        ("XDG_CONFIG_HOME", "/home/operator/.config"),
        ("SUBC_REGISTRATION_FD", "4:12345"),
        ("SUBC_REGISTRATION_PIPE", "unused-pipe"),
        ("SUBC_DAEMON_PID", "12345"),
        // The daemon starts this module with its launch nonce in the
        // environment; the browser must not receive it.
        ("SUBC_LAUNCH_NONCE", "0123456789abcdef"),
        ("SUBC_LAUNCH_NONCE_FD", "3:12345"),
    ]));
    let mut expected = pairs(&[("XDG_CONFIG_HOME", "/tmp/browser-profile/config")]);
    expected.extend(named);
    expected.extend(std::env::var_os("HOME").map(|home| ("HOME".into(), home)));
    for (manager, own) in [(Some(manager(&hostile)), vec![]), (None, hostile)] {
        let screen = BrowserScreen::choose(None, std::future::ready(manager), own).unwrap();
        assert_eq!(
            browser_launch_environment(Path::new("/tmp/browser-profile"), &screen),
            expected
        );
    }
}
