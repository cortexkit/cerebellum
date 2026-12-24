//! Which screen a browser is started on, or none. This is the one place that
//! decides it, once for each start.
//!
//! A browser finds its screen through environment variables, and this process
//! may not have them. As a systemd user service it starts with the user
//! manager, which can be before the person's desktop runs. The desktop then puts
//! its variables into the manager's environment, but systemd never changes the
//! environment of a service that already runs. So each start asks the manager
//! for its present environment. This process's own environment is the fallback:
//! for a computer without a systemd user manager, for a manager that doesn't
//! answer in time, and for a desktop that didn't tell the manager.
//!
//! A variable that is set proves nothing. Some computers preset `DISPLAY=:0`
//! for every login, also where that display belongs to another account or
//! doesn't exist. Only a screen that this account can open counts, and only if
//! its server runs as this account or as root: whoever runs the server sees the
//! browser's signed-in pages and can send it keys and clicks.
//!
//! The browser connects again by itself, so another account could still take the
//! socket's place in between, but only if the real server ends at that moment.

use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cerebellum_linux::bridge::PeerCredentials;
use cerebellum_linux::session::{
    connect_peer, own_or_root_peer, user_manager_environment, Environment,
};
use serde_json::{json, Value};
use tokio::time::timeout_at;

/// The limit for reading the manager's environment and opening its screen, and
/// again for opening the screen of this process's own environment. These are
/// local calls that take milliseconds. A manager or display server that hangs
/// must not use up the time the browser needs to start.
const STEP_LIMIT: Duration = Duration::from_secs(1);

/// The variables that name a screen and how to reach it. They belong together:
/// an `XAUTHORITY` of one session doesn't open the `DISPLAY` of another.
///
/// This must remain an allowlist. Inheriting either environment, or trying to
/// deny known injection variables, could pass `LD_PRELOAD` (or a new equivalent)
/// and make the attested executable's behaviour externally controlled without
/// falsifying its recorded image identity.
const SCREEN_VARIABLES: [&str; 4] = [
    "DISPLAY",
    "XAUTHORITY",
    "XDG_RUNTIME_DIR",
    "WAYLAND_DISPLAY",
];

/// The refusal for a computer without a screen that a browser could use.
pub(super) fn no_desktop_refusal() -> Value {
    json!({
        "outcome": "launch_refused",
        // The word `computer_use` replies with, too.
        "reason_code": "no_supported_session",
        "remedy": "This computer shows no desktop that the browser can open its windows on. Repeating the call won't help. Ask the person to sign in to a Linux desktop session on this computer first.",
    })
}

/// Sees who runs a display server, before anything is sent to it.
type AdmitPeer<'a> = &'a (dyn Fn(&PeerCredentials) -> bool + Sync);

type Variables = Vec<(OsString, OsString)>;

/// The display server this account could open and the browser must use, with the
/// variables that lead to it, all from one environment.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserScreen {
    argument: &'static str,
    variables: Variables,
}

impl BrowserScreen {
    /// Find the screen as it is now, or `None`. `call_deadline` is when the
    /// whole launch must end, if it has such a time.
    pub fn read(call_deadline: Option<Instant>) -> Option<Self> {
        Self::choose(
            call_deadline,
            user_manager_environment(),
            std::env::vars_os(),
            &own_or_root_peer,
        )
    }

    /// The browser argument that names the display server. Without it, the
    /// browser could pick another one than the one that was opened here. The
    /// start scripts of Google Chrome and Debian's Chromium pass the caller's
    /// arguments last, and Chromium takes the last value of a switch, so this
    /// one wins over a switch from the computer's own configuration.
    pub fn argument(&self) -> OsString {
        self.argument.into()
    }

    fn choose(
        call_deadline: Option<Instant>,
        manager: impl Future<Output = Option<Environment>> + Send,
        own: impl IntoIterator<Item = (OsString, OsString)>,
        admit: AdmitPeer<'_>,
    ) -> Option<Self> {
        let own = screen_variables(own);
        within_limit(call_deadline, |deadline| async move {
            let manager = timeout_at(deadline, manager).await.ok()??;
            let manager = manager
                .into_iter()
                .map(|(name, value)| (name.into(), value.into()));
            // The manager keeps `DISPLAY=localhost:10.0` after the SSH login
            // behind it has ended. Any account can then listen on that port,
            // and a port doesn't tell who does. So `tcp` is false here.
            Self::open(deadline, screen_variables(manager), false, admit).await
        })
        .or_else(|| {
            within_limit(call_deadline, |deadline| {
                Self::open(deadline, own, true, admit)
            })
        })
    }

    /// The X11 server of this environment if it lets this account in, or else
    /// its Wayland server. Only the variables of the chosen one are kept: the
    /// other may be stale or lead to another account's server. `tcp` allows an
    /// X11 display with a host name.
    async fn open(
        deadline: tokio::time::Instant,
        mut variables: Variables,
        tcp: bool,
        admit: AdmitPeer<'_>,
    ) -> Option<Self> {
        // First, because it takes no time, while an X11 server may use it all.
        let wayland = wayland_opens(&variables, admit).await;
        let x11 = timeout_at(deadline, x11_opens(&variables, tcp, admit));
        let (argument, others): (_, &[&str]) = if x11.await.unwrap_or(false) {
            ("--ozone-platform=x11", &["WAYLAND_DISPLAY"])
        } else if wayland {
            ("--ozone-platform=wayland", &["DISPLAY", "XAUTHORITY"])
        } else {
            return None;
        };
        variables.retain(|(name, _)| !others.iter().any(|other| name == other));
        Some(Self {
            argument,
            variables,
        })
    }

    #[cfg(test)]
    pub(super) fn for_test() -> Self {
        Self {
            argument: "--ozone-platform=x11",
            variables: vec![("DISPLAY".into(), ":77".into())],
        }
    }
}

fn screen_variables(environment: impl IntoIterator<Item = (OsString, OsString)>) -> Variables {
    let mut environment = environment
        .into_iter()
        .collect::<std::collections::HashMap<_, _>>();
    SCREEN_VARIABLES
        .into_iter()
        .filter_map(|name| environment.remove_entry(OsStr::new(name)))
        .collect()
}

fn variable<'a>(variables: &'a Variables, name: &str) -> Option<&'a OsStr> {
    variables
        .iter()
        .find_map(|(known, value)| (known == name).then_some(value.as_os_str()))
}

async fn wayland_opens(variables: &Variables, admit: AdmitPeer<'_>) -> bool {
    let (Some(directory), Some(display)) = (
        variable(variables, "XDG_RUNTIME_DIR"),
        variable(variables, "WAYLAND_DISPLAY").filter(|display| !display.is_empty()),
    ) else {
        return false;
    };
    // An absolute display name replaces the directory, as it does in the
    // Wayland library.
    connect_peer(&Path::new(directory).join(display), admit)
        .await
        .is_ok()
}

async fn x11_opens(variables: &Variables, tcp: bool, admit: AdmitPeer<'_>) -> bool {
    let Some(display) = variable(variables, "DISPLAY").and_then(OsStr::to_str) else {
        return false;
    };
    let authority = variable(variables, "XAUTHORITY")
        .map(PathBuf::from)
        .or_else(|| {
            // The browser gets this process's HOME, so it looks there too.
            std::env::var_os("HOME").map(|home| Path::new(&home).join(".Xauthority"))
        });
    cerebellum_linux::x11::open_display(display, authority.as_deref(), tcp, admit)
        .await
        .is_ok()
}

/// Run `reading`, which must end by the deadline it is given: `STEP_LIMIT` from
/// now or `call_deadline`. It gets a thread of its own because a caller may
/// already run inside an async runtime, which can't wait for another one.
fn within_limit<F: Future<Output = Option<BrowserScreen>>>(
    call_deadline: Option<Instant>,
    reading: impl FnOnce(tokio::time::Instant) -> F + Send,
) -> Option<BrowserScreen> {
    let limit = Instant::now() + STEP_LIMIT;
    let deadline = call_deadline.map_or(limit, |deadline| deadline.min(limit));
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("browser-screen".into())
            .spawn_scoped(scope, move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .ok()?;
                let screen = runtime.block_on(reading(deadline.into()));
                // Looking up a host name and reading the authority file can't
                // be cancelled, so don't wait for them.
                runtime.shutdown_background();
                screen
            })
            .ok()?
            .join()
            .ok()
            .flatten()
    })
}

/// Exposed so the live probe can call it rather than mirroring it.
///
/// Two hand-written mirrors of launch inputs have drifted from production: the
/// argument shape, and this environment. The second drift made the probe's
/// discovery walk run a browser with no display -- so it measured a process the
/// real launch never runs, and reported a clean failure about the wrong thing.
/// A probe that diverges from production in a way that makes it PASS is worse
/// than one that fails, because it certifies something nobody built.
///
/// Not part of the module's supported surface; it exists for the probe.
///
/// `HOME` is always this process's own, whichever environment named the screen.
///
/// Unlike macOS, this sets no crash-report location: `XDG_CONFIG_HOME` below
/// already points into the agent's own profile directory, and Chromium on
/// Linux derives its crash database from it, so crash reports stay inside the
/// profile the agent owns rather than reaching the person's own Chrome folder.
#[doc(hidden)]
pub fn browser_launch_environment(
    profile_directory: &Path,
    screen: &BrowserScreen,
) -> Vec<(OsString, OsString)> {
    let mut environment = vec![(
        OsString::from("XDG_CONFIG_HOME"),
        profile_directory.join("config").into_os_string(),
    )];
    environment.extend(screen.variables.iter().cloned());
    environment.extend(std::env::var_os("HOME").map(|home| (OsString::from("HOME"), home)));
    environment
}

#[cfg(test)]
mod tests;
