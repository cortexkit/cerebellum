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
//! doesn't exist. Only a screen that this account can open counts.

use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cerebellum_linux::session::{user_manager_environment, Environment};
use serde_json::{json, Value};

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

/// A screen this account could open: the variables that lead a browser to it,
/// all from one environment.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserScreen {
    variables: Vec<(OsString, OsString)>,
}

impl BrowserScreen {
    /// Find the screen as it is now, or `None`. `call_deadline` is when the
    /// whole launch must end, if it has such a time.
    pub fn read(call_deadline: Option<Instant>) -> Option<Self> {
        Self::choose(
            call_deadline,
            user_manager_environment(),
            std::env::vars_os(),
        )
    }

    fn choose(
        call_deadline: Option<Instant>,
        manager: impl Future<Output = Option<Environment>> + Send,
        own: impl IntoIterator<Item = (OsString, OsString)>,
    ) -> Option<Self> {
        within_limit(call_deadline, async {
            let manager = manager.await?.into_iter();
            Self::from_environment(manager.map(|(name, value)| (name.into(), value.into())))
                .opened()
                .await
        })
        .or_else(|| within_limit(call_deadline, Self::from_environment(own).opened()))
    }

    fn from_environment(environment: impl IntoIterator<Item = (OsString, OsString)>) -> Self {
        let mut environment = environment
            .into_iter()
            .collect::<std::collections::HashMap<_, _>>();
        Self {
            variables: SCREEN_VARIABLES
                .into_iter()
                .filter_map(|name| environment.remove_entry(OsStr::new(name)))
                .collect(),
        }
    }

    fn variable(&self, name: &str) -> Option<&OsStr> {
        self.variables
            .iter()
            .find_map(|(known, value)| (known == name).then_some(value.as_os_str()))
    }

    /// This screen, if a Wayland or X11 server really lets this account in.
    async fn opened(self) -> Option<Self> {
        if let (Some(directory), Some(display)) = (
            self.variable("XDG_RUNTIME_DIR"),
            self.variable("WAYLAND_DISPLAY")
                .filter(|display| !display.is_empty()),
        ) {
            // An absolute display name replaces the directory, as it does in
            // the Wayland library.
            let socket = Path::new(directory).join(display);
            if tokio::net::UnixStream::connect(socket).await.is_ok() {
                return Some(self);
            }
        }
        let display = self.variable("DISPLAY")?.to_str()?;
        let authority = self.variable("XAUTHORITY").map(PathBuf::from).or_else(|| {
            // The browser gets this process's HOME, so it looks there too.
            std::env::var_os("HOME").map(|home| Path::new(&home).join(".Xauthority"))
        });
        cerebellum_linux::x11::open_display(display, authority.as_deref())
            .await
            .ok()?;
        Some(self)
    }

    #[cfg(test)]
    pub(super) fn for_test() -> Self {
        Self {
            variables: vec![("DISPLAY".into(), ":77".into())],
        }
    }
}

/// Run `reading` until it ends, until `STEP_LIMIT` or until `call_deadline`. It
/// gets a thread of its own because a caller may already run inside an async
/// runtime, which can't wait for another one.
fn within_limit(
    call_deadline: Option<Instant>,
    reading: impl Future<Output = Option<BrowserScreen>> + Send,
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
                let read = runtime
                    .block_on(async { tokio::time::timeout_at(deadline.into(), reading).await });
                // Looking up a host name can't be cancelled, so don't wait for it.
                runtime.shutdown_background();
                read.ok().flatten()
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
