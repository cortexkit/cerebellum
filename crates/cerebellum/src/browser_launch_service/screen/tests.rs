use super::rule::Accounts;
use super::*;
use cerebellum_linux::bridge::{read_effective_uid, PeerCredentials};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixListener};
use std::sync::atomic::{AtomicU32, Ordering};

/// A runtime directory with a Wayland server that accepts connections.
struct Desktop {
    directory: PathBuf,
    server: Option<UnixListener>,
}

impl Desktop {
    fn new(case: &str) -> Self {
        let directory = PathBuf::from(format!("/tmp/ck-screen-{case}-{}", std::process::id()));
        cerebellum_core::private_fs::create_dir(&directory).unwrap();
        let server = Some(UnixListener::bind(directory.join("wayland-0")).unwrap());
        Self { directory, server }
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

fn ours(_: &PeerCredentials) -> Option<DisplayOwner> {
    Some(DisplayOwner::ThisAccount)
}

fn root(_: &PeerCredentials) -> Option<DisplayOwner> {
    Some(DisplayOwner::Root)
}

/// For the tests in which no display server runs as root.
async fn not_asked(_: u16) -> Accounts {
    panic!("only the display of a root server needs the question")
}

fn choose(
    manager: Option<Environment>,
    own: Vec<(OsString, OsString)>,
) -> Option<Vec<(OsString, OsString)>> {
    BrowserScreen::choose(
        None,
        std::future::ready(manager),
        own,
        &Rule::pretend(ours, not_asked),
    )
    .map(|screen| screen.variables)
}

/// A display server that never answers, and the `DISPLAY` that leads to it. No
/// other test gets the same number, also after this server has ended.
fn silent_display() -> (UnixListener, String) {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    loop {
        let number =
            50_000 + 8 * (std::process::id() % 1_900) + NEXT.fetch_add(1, Ordering::Relaxed);
        let name = SocketAddr::from_abstract_name(format!("/tmp/.X11-unix/X{number}")).unwrap();
        if let Ok(listener) = UnixListener::bind_addr(&name) {
            return (listener, format!(":{number}"));
        }
    }
}

/// A server that lets every client in, and the `DISPLAY` that leads to it.
fn open_display() -> String {
    use std::io::{Read, Write};

    let (listener, display) = silent_display();
    std::thread::spawn(move || {
        for client in listener.incoming() {
            let mut client = client.unwrap();
            if client.read(&mut [0; 1024]).unwrap() == 0 {
                continue;
            }
            // The smallest set-up reply that accepts a client and names one
            // screen.
            let mut reply = [0_u8; 80];
            (reply[0], reply[2], reply[28]) = (1, 11, 1);
            reply[6..8].copy_from_slice(&18_u16.to_ne_bytes());
            client.write_all(&reply).unwrap();
        }
    });
    display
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
    let screen = BrowserScreen::choose(
        None,
        std::future::pending(),
        desktop.variables(),
        &Rule::pretend(ours, not_asked),
    );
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
        &Rule::pretend(ours, not_asked),
    );
    assert_eq!(screen, None);
    assert!(started.elapsed() < STEP_LIMIT);
}

#[test]
fn without_a_server_there_is_no_screen_whatever_the_variables_say() {
    let stale = pairs(&[("DISPLAY", &stale_display())]);
    let gone = Desktop::new("gone").variables();
    // A compositor that crashed leaves its socket file behind.
    let mut crashed = Desktop::new("crashed");
    crashed.server.take();
    assert!(crashed.directory.join("wayland-0").exists());
    let crashed = crashed.variables();
    for named in [vec![], pairs(&[("DISPLAY", "")]), stale, gone, crashed] {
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

/// Another account may listen where an ended desktop did.
#[test]
fn a_wayland_server_of_another_account_is_no_screen() {
    let desktop = Desktop::new("stranger");
    let manager = std::future::ready(Some(manager(&desktop.variables())));
    let screen = BrowserScreen::choose(
        None,
        manager,
        desktop.variables(),
        &Rule::pretend(|_| None, not_asked),
    );
    assert_eq!(screen, None);
}

/// The browser gets the variables and the switch of one display server that
/// opened. X11 comes first. The variables of the other server must not reach
/// the browser.
#[test]
fn the_browser_is_told_only_the_display_server_that_opened() {
    let desktop = Desktop::new("chosen");
    let runtime = &desktop.variables()[..1];
    let (_listener, silent) = silent_display();
    for (display, wayland, x11) in [
        (open_display(), true, true),
        // The Wayland server belongs to another account.
        (open_display(), false, true),
        (stale_display(), true, false),
        (silent, true, false),
    ] {
        let named = pairs(&[("DISPLAY", &display), ("XAUTHORITY", "/own/xauth")]);
        let own = [named.clone(), desktop.variables()].concat();
        // The Wayland server is asked first.
        let asked = AtomicU32::new(0);
        let admit = |peer: &PeerCredentials| {
            let first = asked.fetch_add(1, Ordering::Relaxed) == 0;
            (wayland || !first).then(|| ours(peer)).flatten()
        };
        let screen = BrowserScreen::choose(
            None,
            std::future::ready(None),
            own,
            &Rule::pretend(admit, not_asked),
        )
        .expect(&display);
        if x11 {
            assert_eq!(screen.argument(), "--ozone-platform=x11");
            assert_eq!(screen.variables, [&named, runtime].concat());
        } else {
            assert_eq!(screen.argument(), "--ozone-platform=wayland");
            assert_eq!(screen.variables, desktop.variables());
        }
        assert!(crate::custody::arguments_are_quarantinable(&[screen
            .argument()
            .into_string()
            .unwrap()]));
    }
}

/// Another person's desktop can let this account in, but would show them the
/// browser. An unclear answer is no reason to leave somebody without a browser.
#[test]
fn a_root_display_is_refused_only_if_it_is_known_to_be_another_accounts() {
    let own = read_effective_uid();
    let other = own + 1;
    for (accounts, opens) in [
        (Some(vec![other]), false),
        (Some(vec![other, own]), true),
        (Some(vec![own]), true),
        // No session names the display.
        (Some(vec![]), true),
        // There is no logind.
        (None, true),
    ] {
        let display = open_display();
        let named = pairs(&[("DISPLAY", &display)]);
        let answer = |number| {
            assert_eq!(format!(":{number}"), display);
            std::future::ready(accounts.clone())
        };
        for (manager, own) in [(Some(manager(&named)), vec![]), (None, named.clone())] {
            let manager = std::future::ready(manager);
            let screen = BrowserScreen::choose(None, manager, own, &Rule::pretend(root, answer));
            assert_eq!(screen.is_some(), opens, "{accounts:?}");
        }
    }
}

/// The browser goes to this account's own Wayland desktop instead.
#[test]
fn a_root_display_of_another_account_leaves_the_wayland_server() {
    let desktop = Desktop::new("beside");
    let mut own = pairs(&[("DISPLAY", &open_display())]);
    own.extend(desktop.variables());
    let other = |_| std::future::ready(Some(vec![read_effective_uid() + 1]));
    let screen = BrowserScreen::choose(
        None,
        std::future::ready(None),
        own,
        &Rule::pretend(root, other),
    )
    .unwrap();
    assert_eq!(screen.argument(), "--ozone-platform=wayland");
    assert_eq!(screen.variables, desktop.variables());
}

#[test]
fn a_silent_logind_ends_in_time_and_leaves_the_root_display() {
    let named = pairs(&[("DISPLAY", &open_display())]);
    let silent = |_| std::future::pending();
    for (limit, longest) in [
        (None, 3 * STEP_LIMIT),
        (Some(Duration::from_millis(500)), STEP_LIMIT),
    ] {
        let started = Instant::now();
        let screen = BrowserScreen::choose(
            limit.map(|limit| started + limit),
            std::future::ready(Some(manager(&named))),
            vec![],
            &Rule::pretend(root, silent),
        );
        assert_eq!(screen.map(|screen| screen.variables), Some(named.clone()));
        assert!(started.elapsed() >= limit.unwrap_or(STEP_LIMIT));
        assert!(started.elapsed() < longest);
    }
}

/// The manager can keep an SSH display after the SSH login behind it has ended,
/// and this process may have started with the manager's environment.
#[test]
fn a_display_with_a_host_name_never_counts_and_is_not_connected_to() {
    let (listener, number) = loop {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        if let Some(number) = port.checked_sub(6000) {
            break (listener, number);
        }
    };
    listener.set_nonblocking(true).unwrap();
    let named = pairs(&[("DISPLAY", &format!("127.0.0.1:{number}"))]);
    assert_eq!(choose(Some(manager(&named)), vec![]), None);
    assert_eq!(choose(None, named), None);
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn nothing_but_the_screen_and_the_proxy_reaches_the_browser_from_either_environment() {
    let desktop = Desktop::new("hostile");
    let mut named = pairs(&[
        ("DISPLAY", open_display().as_str()),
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
        // Writes the keys of every encrypted connection into a file.
        ("SSLKEYLOGFILE", "/tmp/keys"),
        ("https_proxy", "http://proxy.example:3128"),
        ("NO_PROXY", "intranet.example"),
    ]));
    let proxy = pairs(&[
        ("https_proxy", "http://proxy.example:3128"),
        ("NO_PROXY", "intranet.example"),
    ]);
    // The browser gets X11, so not the name of the Wayland server.
    named.truncate(3);
    for (manager, own) in [(Some(manager(&hostile)), vec![]), (None, hostile)] {
        let mut expected = pairs(&[("XDG_CONFIG_HOME", "/tmp/browser-profile/config")]);
        expected.extend(named.clone());
        expected.extend(proxy.clone());
        expected.extend(std::env::var_os("HOME").map(|home| ("HOME".into(), home)));
        let manager = std::future::ready(manager);
        let screen =
            BrowserScreen::choose(None, manager, own, &Rule::pretend(ours, not_asked)).unwrap();
        assert_eq!(
            browser_launch_environment(Path::new("/tmp/browser-profile"), &screen),
            expected
        );
    }
}

/// A company network is often reachable only through its proxy, and only the
/// manager may know it: this process can have started before it was set.
#[test]
fn the_proxy_comes_from_one_environment_and_this_processs_own_is_first() {
    let desktop = Desktop::new("proxy");
    let with = |proxy: &[(&str, &str)]| {
        let mut variables = desktop.variables();
        variables.extend(pairs(proxy));
        variables
    };
    let theirs: &[_] = &[
        ("https_proxy", "http://manager.example:3128"),
        ("no_proxy", "manager.example"),
    ];
    let ours_only: &[_] = &[("HTTPS_PROXY", "http://own.example:3128")];
    let screenless = pairs(theirs);
    for (manager_has, own_has, expected) in [
        (Some(with(theirs)), with(&[]), theirs),
        (Some(with(theirs)), with(ours_only), ours_only),
        (None, with(ours_only), ours_only),
        // The manager knows the proxy, but its screen doesn't open.
        (Some(screenless), with(&[]), theirs),
        (Some(with(&[])), with(&[]), &[]),
    ] {
        let screen = BrowserScreen::choose(
            None,
            std::future::ready(manager_has.as_deref().map(manager)),
            own_has,
            &Rule::pretend(ours, not_asked),
        )
        .unwrap();
        assert_eq!(screen.variables, desktop.variables());
        assert_eq!(screen.proxy, pairs(expected));
    }
}
