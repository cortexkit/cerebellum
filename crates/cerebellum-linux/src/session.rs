//! Logind and session-bus access. No query starts a D-Bus service.

use std::collections::BTreeMap;
use std::os::fd::AsFd;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use tokio::time::{timeout_at, Instant};
use zbus::address::{transport::UnixSocket, Transport};
use zbus::{connection::Builder, Connection, DynamicType, OwnedObjectPath, OwnedVariant, Variant};

use crate::atspi::{guarded_call, unique_owner, CallError};
use crate::bridge::{read_peer_credentials, PeerCredentials};
use crate::identity::IdentityReader;
use crate::x11::display::parse_local;
use crate::x11::server::{ServerPeer, SOCKET_DIRECTORY};
use crate::x11::ProvenX11Server;

const LOGIN: &str = "org.freedesktop.login1";
const LOGIN_PATH: &str = "/org/freedesktop/login1";
const SYSTEMD: &str = "org.freedesktop.systemd1";
const A11Y: &str = "org.a11y.Bus";
const A11Y_PATH: &str = "/org/a11y/bus";
const A11Y_STATUS: &str = "org.a11y.Status";
const A11Y_ENABLED: &str = "IsEnabled";
const SYSTEM_BUS: &str = "unix:path=/run/dbus/system_bus_socket";

/// One entry of logind's `ListSessions`: id, account, account name, seat, path.
type ListedSession = (String, u32, String, String, OwnedObjectPath);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionKind {
    X11,
    Wayland,
}

pub type Environment = BTreeMap<String, String>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessibilityBus {
    pub address: String,
    pub id: String,
    pub daemon: crate::atspi::DaemonPeer,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopSession {
    pub id: String,
    pub kind: SessionKind,
    pub locked: bool,
    pub environment: Environment,
    pub accessibility: Option<AccessibilityBus>,
}

/// A selection made by logind, with the original system-bus connection.
#[derive(Clone)]
pub struct LogindSession {
    system: Connection,
    owner: String,
    path: OwnedObjectPath,
    x11: Option<X11DisplayBinding>,
}

impl LogindSession {
    pub fn identity(&self) -> (String, String, String) {
        (
            self.system.server_guid().to_string(),
            self.owner.clone(),
            self.path.to_string(),
        )
    }

    pub async fn active_and_locked(&self) -> Result<(bool, bool), SessionRefusal> {
        tokio::try_join!(
            session_property(&self.system, &self.owner, &self.path, "Active"),
            session_property(&self.system, &self.owner, &self.path, "LockedHint"),
        )
    }

    /// Mint a token if this selection has no outstanding Xorg package check.
    pub fn cached_x11_server(
        &self,
        cache: &X11ProofCache,
    ) -> Result<Option<ProvenX11Server>, SessionRefusal> {
        self.x11.as_ref().ok_or(NoSupportedSession)?.cached(cache)
    }

    /// Finish an outstanding proof off the session reader. The caller must
    /// re-read logind and match the selection before opening X after a wait.
    pub async fn bind_x11_display(
        &self,
        cache: &X11ProofCache,
    ) -> Result<ProvenX11Server, SessionRefusal> {
        bind_x11_display(self.x11.as_ref().ok_or(NoSupportedSession)?, cache).await
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionRefusal {
    NoSupportedSession,
    RootX11Server,
}

pub use SessionRefusal::NoSupportedSession;

struct SocketPaths<'a> {
    runtime: &'a Path,
    x11: &'a Path,
}

/// Re-read the manager's environment even if the logind session has not changed.
/// The process environment is only a fallback for an unreachable user manager.
pub async fn resolve_with_logind(
    require_accessibility: bool,
) -> Result<(DesktopSession, LogindSession), SessionRefusal> {
    // Use the real system bus rather than treating a launcher's environment as
    // authority for logind's session and lock-state readings.
    let system = desk_step!(
        "session::resolve",
        "connect system D-Bus",
        connect(SYSTEM_BUS).await.map_err(|_| NoSupportedSession)
    )?;
    // SAFETY: geteuid has no arguments and returns the caller's effective uid.
    let uid = unsafe { libc::geteuid() };
    let runtime = PathBuf::from(format!("/run/user/{uid}"));
    let manager_address = format!("unix:path={}/bus", runtime.display());
    let user = desk_step!(
        "session::resolve",
        "connect user-manager D-Bus (optional)",
        connect(&manager_address)
            .await
            .map_err(|_| NoSupportedSession)
    )
    .ok();
    desk_step!(
        "session::resolve",
        "discover logind/AT-SPI session",
        resolve_bound_on(
            &system,
            user.as_ref(),
            uid,
            std::process::id(),
            &SocketPaths {
                runtime: &runtime,
                x11: Path::new(SOCKET_DIRECTORY),
            },
            || {
                std::env::vars_os()
                    .filter_map(|(key, value)| {
                        Some((key.into_string().ok()?, value.into_string().ok()?))
                    })
                    .collect()
            },
            require_accessibility,
        )
        .await
    )
}

async fn connect(address: &str) -> zbus::Result<Connection> {
    Builder::address(address).build().await
}

async fn property<T: TryFrom<OwnedVariant>>(
    system: &Connection,
    destination: &str,
    path: &str,
    interface: &str,
    name: &str,
) -> Result<T, SessionRefusal> {
    let value: OwnedVariant = guarded_call(
        system,
        destination,
        path,
        "org.freedesktop.DBus.Properties",
        "Get",
        &(interface, name),
    )
    .await
    .map_err(|_| NoSupportedSession)?;
    T::try_from(value).map_err(|_| NoSupportedSession)
}

async fn logind<B, R>(
    system: &Connection,
    owner: &str,
    method: &str,
    body: &B,
) -> Result<R, CallError>
where
    B: Serialize + DynamicType,
    R: for<'d> zbus::wire::DynamicDeserialize<'d>,
{
    guarded_call(
        system,
        owner,
        LOGIN_PATH,
        "org.freedesktop.login1.Manager",
        method,
        body,
    )
    .await
}

async fn session_of(
    system: &Connection,
    owner: &str,
    pid: u32,
) -> Result<OwnedObjectPath, CallError> {
    logind(system, owner, "GetSessionByPID", &(pid,)).await
}

async fn selected_session(
    system: &Connection,
    owner: &str,
    uid: u32,
    pid: u32,
) -> Result<OwnedObjectPath, SessionRefusal> {
    match session_of(system, owner, pid).await {
        Ok(path) => Ok(path),
        Err(CallError::Method(name))
            if name.as_str() == "org.freedesktop.login1.NoSessionForPID" =>
        {
            let user: OwnedObjectPath = logind(system, owner, "GetUser", &(uid,))
                .await
                .map_err(|_| NoSupportedSession)?;
            let (_, path): (String, OwnedObjectPath) = property(
                system,
                owner,
                user.as_str(),
                "org.freedesktop.login1.User",
                "Display",
            )
            .await?;
            Ok(path)
        }
        Err(_) => Err(NoSupportedSession),
    }
}

async fn session_property<T: TryFrom<OwnedVariant>>(
    system: &Connection,
    owner: &str,
    path: &OwnedObjectPath,
    name: &str,
) -> Result<T, SessionRefusal> {
    property(
        system,
        owner,
        path.as_str(),
        "org.freedesktop.login1.Session",
        name,
    )
    .await
}

fn require_x11_peer_uid(peer_uid: u32, session_uid: u32) -> Result<(), SessionRefusal> {
    match peer_uid {
        0 => Err(SessionRefusal::RootX11Server),
        uid if uid == session_uid => Ok(()),
        _ => Err(NoSupportedSession),
    }
}

/// Who runs a display server that a browser may use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayOwner {
    ThisAccount,
    /// Root can read everything of this account anyway, but it may run this
    /// display for another account.
    Root,
}

/// Who runs the display server at the other end of a socket, or `None` for
/// another account than this one or root.
pub fn display_owner(peer: &PeerCredentials) -> Option<DisplayOwner> {
    if peer.uid == crate::bridge::read_effective_uid() {
        Some(DisplayOwner::ThisAccount)
    } else {
        (peer.uid == 0).then_some(DisplayOwner::Root)
    }
}

/// Connect to a display server's socket. `admit` sees who listens there before
/// anything is sent, and `None` from it ends the connection. After a desktop has
/// ended, any account can listen in its place, for example in `/tmp/.X11-unix`,
/// which is open to everyone.
pub async fn connect_peer(
    socket: &Path,
    admit: &(dyn Fn(&PeerCredentials) -> Option<DisplayOwner> + Sync),
) -> std::io::Result<(tokio::net::UnixStream, DisplayOwner)> {
    let stream = tokio::net::UnixStream::connect(socket).await?;
    let owner = admit(&read_peer_credentials(stream.as_fd())?)
        .ok_or(std::io::ErrorKind::PermissionDenied)?;
    Ok((stream, owner))
}

/// The accounts of the logind sessions that have the display with this number on
/// this computer. `None` when logind can't be reached or doesn't answer as
/// expected. The caller bounds the wait.
pub async fn accounts_of_display(number: u16) -> Option<Vec<u32>> {
    accounts_of_display_on(&connect(SYSTEM_BUS).await.ok()?, number).await
}

async fn accounts_of_display_on(system: &Connection, number: u16) -> Option<Vec<u32>> {
    let owner = unique_owner(system, LOGIN).await.ok()?;
    let sessions: Vec<ListedSession> = logind(system, &owner, "ListSessions", &()).await.ok()?;
    let mut accounts = Vec::new();
    for (_, account, _, _, path) in sessions {
        // Logind keeps a session that its person has left while one of its programs
        // still runs. The display may already be another person's.
        let state = session_property::<String>(system, &owner, &path, "State").await;
        if state.is_ok_and(|state| state == "closing") {
            continue;
        }
        // A session that can't be read has probably ended since it was listed.
        let display = session_property::<String>(system, &owner, &path, "Display").await;
        // Logind may write `:0` where a program writes `:0.0`. A display with a
        // host name is on another computer or behind an SSH login.
        let display = display.ok().and_then(|display| parse_local(&display).ok());
        if display.is_some_and(|display| display.display == number) {
            accounts.push(account);
        }
    }
    Some(accounts)
}

#[derive(Clone)]
struct X11DisplayBinding {
    peer: Arc<ServerPeer>,
    needs_xorg: bool,
}

/// A session's successful Xorg package check and the worker that reads its
/// package database. Logind and kernel peer evidence are always read afresh.
#[derive(Default)]
pub struct X11ProofCache {
    checked: Mutex<Option<Arc<ServerPeer>>>,
    worker: Arc<tokio::sync::Mutex<Option<IdentityReader>>>,
}

impl X11DisplayBinding {
    fn cached(&self, cache: &X11ProofCache) -> Result<Option<ProvenX11Server>, SessionRefusal> {
        self.peer.check_current()?;
        if self.needs_xorg {
            let checked = cache
                .checked
                .lock()
                .map_err(|_| NoSupportedSession)?
                .clone();
            if !checked.is_some_and(|checked| checked.matches(&self.peer)) {
                return Ok(None);
            }
        }
        Ok(Some(self.peer.clone().seal()))
    }
}

async fn bind_x11_display(
    binding: &X11DisplayBinding,
    cache: &X11ProofCache,
) -> Result<ProvenX11Server, SessionRefusal> {
    if let Some(server) = binding.cached(cache)? {
        return Ok(server);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut worker = timeout_at(deadline, cache.worker.clone().lock_owned())
        .await
        .map_err(|_| NoSupportedSession)?;
    if let Some(server) = binding.cached(cache)? {
        return Ok(server);
    }
    let peer = binding.peer.clone();
    let prove = move || {
        // Keep the worker slot through a timeout so another request cannot
        // launch an overlapping package database scan.
        if worker.is_none() {
            *worker = Some(IdentityReader::new().map_err(|_| NoSupportedSession)?);
        }
        peer.check_xorg(worker.as_ref().ok_or(NoSupportedSession)?)?;
        Ok::<_, SessionRefusal>(worker)
    };
    #[cfg(feature = "desk-probe")]
    let prove = crate::desk_trace::carry(prove);
    let mut task = tokio::task::spawn_blocking(prove);
    let result = timeout_at(deadline, &mut task).await;
    let Ok(Ok(Ok(_worker))) = result else {
        task.abort();
        return Err(NoSupportedSession);
    };
    binding.peer.check_current()?;
    if Instant::now() >= deadline {
        return Err(NoSupportedSession);
    }
    *cache.checked.lock().map_err(|_| NoSupportedSession)? = Some(binding.peer.clone());
    Ok(binding.peer.clone().seal())
}

async fn read_x11_display(
    system: &Connection,
    logind_owner: &str,
    selected: &OwnedObjectPath,
    uid: u32,
    socket_paths: &SocketPaths<'_>,
    environment: &Environment,
    needs_xorg: bool,
) -> Result<X11DisplayBinding, SessionRefusal> {
    let display = environment.get("DISPLAY").ok_or(NoSupportedSession)?;
    if needs_xorg && !display.starts_with(':') {
        return Err(NoSupportedSession);
    }
    let authority = environment
        .get("XAUTHORITY")
        .map(PathBuf::from)
        .or_else(|| {
            environment
                .get("HOME")
                .map(|home| Path::new(home).join(".Xauthority"))
        });
    let peer = ServerPeer::probe(socket_paths.x11, display, authority, |peer| {
        require_x11_peer_uid(peer.uid, uid)
    })?;
    // logind takes a numeric PID. Read the held process on both sides of the
    // call so a session reply about a reused PID cannot pass.
    let peer_session = desk_step!(
        "read_x11_display",
        "logind GetSessionByPID for X server",
        session_of(system, logind_owner, peer.pid())
            .await
            .map_err(|_| NoSupportedSession)
    )?;
    peer.check_current()?;
    if &peer_session != selected {
        return Err(NoSupportedSession);
    }
    Ok(X11DisplayBinding {
        peer: Arc::new(peer),
        needs_xorg,
    })
}

#[cfg(test)]
async fn resolve_on(
    system: &Connection,
    user: Option<&Connection>,
    uid: u32,
    pid: u32,
    sockets: &SocketPaths<'_>,
    fallback: impl FnOnce() -> Environment,
    require_accessibility: bool,
) -> Result<DesktopSession, SessionRefusal> {
    let (desktop, selected) = resolve_bound_on(
        system,
        user,
        uid,
        pid,
        sockets,
        fallback,
        require_accessibility,
    )
    .await?;
    if desktop.kind == SessionKind::X11 {
        selected.bind_x11_display(&X11ProofCache::default()).await?;
    }
    Ok(desktop)
}

async fn resolve_bound_on(
    system: &Connection,
    user: Option<&Connection>,
    uid: u32,
    pid: u32,
    sockets: &SocketPaths<'_>,
    fallback: impl FnOnce() -> Environment,
    require_accessibility: bool,
) -> Result<(DesktopSession, LogindSession), SessionRefusal> {
    let logind_owner = unique_owner(system, LOGIN)
        .await
        .map_err(|_| NoSupportedSession)?;
    let selected = desk_step!(
        "session::resolve_on",
        "select caller's logind session",
        selected_session(system, &logind_owner, uid, pid).await
    )?;
    let sessions: Vec<ListedSession> = logind(system, &logind_owner, "ListSessions", &())
        .await
        .map_err(|_| NoSupportedSession)?;
    let mut graphical = None;
    for (id, owner, _, _, path) in sessions {
        if owner != uid || !session_property::<bool>(system, &logind_owner, &path, "Active").await?
        {
            continue;
        }
        if session_property::<String>(system, &logind_owner, &path, "State").await? == "closing" {
            continue;
        }
        let kind = match session_property::<String>(system, &logind_owner, &path, "Type")
            .await?
            .as_str()
        {
            "x11" => SessionKind::X11,
            "wayland" => SessionKind::Wayland,
            _ => continue,
        };
        if graphical.is_some() || path != selected {
            return Err(NoSupportedSession);
        }
        graphical = Some((id, kind));
    }
    let (id, kind) = graphical.ok_or(NoSupportedSession)?;
    let manager = desk_step!(
        "session::resolve_on",
        "read user-manager Environment",
        manager_environment(user).await
    )?;
    let manager_read = manager.is_some();
    let environment = manager.unwrap_or_else(fallback);
    let session_type = match kind {
        SessionKind::X11 => "x11",
        SessionKind::Wayland => "wayland",
    };
    if environment
        .get("XDG_SESSION_TYPE")
        .is_some_and(|value| value != session_type)
    {
        return Err(NoSupportedSession);
    }
    let x11 = match kind {
        SessionKind::X11 => {
            let display: String =
                session_property(system, &logind_owner, &selected, "Display").await?;
            if environment.contains_key("WAYLAND_DISPLAY") {
                return Err(NoSupportedSession);
            }
            if display.is_empty() {
                // The display manager (GNOME's GDM, for one) can start Xorg after
                // logind has created the session, leaving its Display empty.
                // Only the user manager may supply a candidate in that case.
                if !manager_read {
                    return Err(NoSupportedSession);
                }
            } else if environment.get("DISPLAY") != Some(&display) {
                return Err(NoSupportedSession);
            }
            Some(desk_step!(
                "session::resolve_on",
                "read X11 socket peer in logind session",
                read_x11_display(
                    system,
                    &logind_owner,
                    &selected,
                    uid,
                    sockets,
                    &environment,
                    display.is_empty(),
                )
                .await
            )?)
        }
        SessionKind::Wayland => {
            let display = environment
                .get("WAYLAND_DISPLAY")
                .filter(|v| !v.is_empty())
                .ok_or(NoSupportedSession)?;
            let display = Path::new(display);
            let socket_path = if display.is_absolute() {
                display.to_path_buf()
            } else if display.components().count() == 1 {
                let runtime = environment
                    .get("XDG_RUNTIME_DIR")
                    .map(Path::new)
                    .unwrap_or(sockets.runtime);
                if !runtime.is_absolute() {
                    return Err(NoSupportedSession);
                }
                runtime.join(display)
            } else {
                return Err(NoSupportedSession);
            };
            let peer = tokio::net::UnixStream::connect(socket_path)
                .await
                .map_err(|_| NoSupportedSession)?
                .peer_cred()
                .map_err(|_| NoSupportedSession)?;
            let pid = peer
                .pid()
                .and_then(|pid| u32::try_from(pid).ok())
                .filter(|pid| *pid > 0)
                .ok_or(NoSupportedSession)?;
            // GNOME and Plasma run their display server as a service of the
            // account's systemd manager, so it belongs to no session. Then it
            // counts as the account's display session, as this module does.
            if peer.uid() != uid
                || selected_session(system, &logind_owner, uid, pid)
                    .await
                    .ok()
                    .as_ref()
                    != Some(&selected)
            {
                return Err(NoSupportedSession);
            }
            None
        }
    };
    let accessibility = if require_accessibility {
        Some(desk_step!(
            "session::resolve_on",
            "identify AT-SPI bus",
            accessibility_bus(&environment).await
        )?)
    } else {
        None
    };
    let locked = desk_step!(
        "session::resolve_on",
        "read logind LockedHint",
        session_property(system, &logind_owner, &selected, "LockedHint").await
    )?;
    let desktop = DesktopSession {
        id,
        kind,
        locked,
        environment,
        accessibility,
    };
    Ok((
        desktop,
        LogindSession {
            system: system.clone(),
            owner: logind_owner,
            path: selected,
            x11,
        },
    ))
}

/// The present environment of this user's systemd manager, or `None` when it
/// can't be reached or doesn't answer as expected. The caller bounds the wait.
pub async fn user_manager_environment() -> Option<Environment> {
    // SAFETY: geteuid has no arguments and returns the caller's effective uid.
    let uid = unsafe { libc::geteuid() };
    let user = connect(&format!("unix:path=/run/user/{uid}/bus"))
        .await
        .ok()?;
    manager_environment(Some(&user)).await.ok().flatten()
}

async fn manager_environment(
    user: Option<&Connection>,
) -> Result<Option<Environment>, SessionRefusal> {
    let Some(user) = user else {
        return Ok(None);
    };
    let owner = unique_owner(user, SYSTEMD)
        .await
        .map_err(|_| NoSupportedSession)?;
    let entries: Vec<String> = property(
        user,
        &owner,
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
        "Environment",
    )
    .await?;
    let mut environment = Environment::new();
    for entry in entries {
        let (key, value) = entry.split_once('=').ok_or(NoSupportedSession)?;
        if environment
            .insert(key.to_owned(), value.to_owned())
            .is_some()
        {
            return Err(NoSupportedSession);
        }
    }
    Ok(Some(environment))
}

async fn accessibility_bus(environment: &Environment) -> Result<AccessibilityBus, SessionRefusal> {
    let address = if let Some(address) = environment.get("AT_SPI_BUS_ADDRESS") {
        address.clone()
    } else {
        let session_address = desk_step!(
            "accessibility_bus",
            "look up DBUS_SESSION_BUS_ADDRESS",
            environment
                .get("DBUS_SESSION_BUS_ADDRESS")
                .ok_or(NoSupportedSession)
        )?;
        let session = desk_step!(
            "accessibility_bus",
            "connect session D-Bus",
            connect(session_address)
                .await
                .map_err(|_| NoSupportedSession)
        )?;
        desk_step!(
            "accessibility_bus",
            "org.a11y.Bus.GetAddress",
            accessibility_address_on(&session).await
        )?
    };
    crate::atspi::Bus::identify(&address)
        .await
        .map_err(|_| NoSupportedSession)
}

/// How long the desktop gets to say whether its accessibility support is on.
const SWITCH_LIMIT: Duration = Duration::from_millis(500);

/// Read whether the desktop's accessibility support is on. While it's off, many
/// apps, Firefox among them, stay out of the accessibility bus although they
/// are open. `None` when the desktop doesn't answer as expected in time.
pub async fn read_accessibility_switch(environment: &Environment) -> Option<bool> {
    let read = async {
        let session = switch_session(environment, effective_uid()).await?;
        let owner = unique_owner(&session, A11Y).await.ok()?;
        read_switch_on(&session, &owner).await
    };
    timeout_at(Instant::now() + SWITCH_LIMIT, read).await.ok()?
}

/// Turn the switch on and read it back from the same owner. The two readings
/// are before and after the write. No service is activated or asked to turn it off.
pub async fn enable_accessibility_switch(environment: &Environment) -> Option<(bool, bool)> {
    let enable = async {
        let uid = effective_uid();
        let session = switch_session(environment, uid).await?;
        enable_switch_on(&session, uid).await
    };
    timeout_at(Instant::now() + Duration::from_secs(2), enable)
        .await
        .ok()?
}

fn effective_uid() -> u32 {
    // SAFETY: geteuid has no arguments and returns the caller's effective uid.
    unsafe { libc::geteuid() }
}

async fn switch_session(environment: &Environment, uid: u32) -> Option<Connection> {
    let address: zbus::Address = environment.get("DBUS_SESSION_BUS_ADDRESS")?.parse().ok()?;
    let Transport::Unix(unix) = address.transport() else {
        return None;
    };
    let socket = match unix.path() {
        UnixSocket::File(path) => SocketAddr::from_pathname(path),
        UnixSocket::Abstract(name) => SocketAddr::from_abstract_name(name.as_bytes()),
        _ => return None,
    }
    .ok()?;
    let stream = tokio::net::UnixStream::connect_addr(&socket.into())
        .await
        .ok()?;
    // Check the peer of the very socket used for the call, before D-Bus auth.
    if stream.peer_cred().ok()?.uid() != uid {
        return None;
    }
    let session = Builder::unix_stream(stream.into_std().ok()?)
        .build()
        .await
        .ok()?;
    if address
        .guid()
        .is_some_and(|guid| guid != session.server_guid().inner())
    {
        return None;
    }
    Some(session)
}

async fn read_switch_on(session: &Connection, owner: &str) -> Option<bool> {
    property(session, owner, A11Y_PATH, A11Y_STATUS, A11Y_ENABLED)
        .await
        .ok()
}

async fn enable_switch_on(session: &Connection, uid: u32) -> Option<(bool, bool)> {
    let owner = unique_owner(session, A11Y).await.ok()?;
    if read_switch_on(session, &owner).await? {
        return Some((true, true));
    }
    let owner_uid: u32 = guarded_call(
        session,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "GetConnectionUnixUser",
        &(&owner,),
    )
    .await
    .ok()?;
    if owner_uid != uid || unique_owner(session, A11Y).await.ok()? != owner {
        return None;
    }
    // Never direct the write at the well-known name: a new owner must not
    // receive a write intended for the owner whose property was read.
    let written = guarded_call::<_, ()>(
        session,
        &owner,
        A11Y_PATH,
        "org.freedesktop.DBus.Properties",
        "Set",
        &(A11Y_STATUS, A11Y_ENABLED, Variant::from(true)),
    )
    .await
    .is_ok();
    let enabled = read_switch_on(session, &owner).await?;
    if unique_owner(session, A11Y).await.ok()? != owner {
        return None;
    }
    (written || !enabled).then_some((false, enabled))
}

async fn accessibility_address_on(session: &Connection) -> Result<String, SessionRefusal> {
    let owner = unique_owner(session, A11Y)
        .await
        .map_err(|_| NoSupportedSession)?;
    guarded_call(session, &owner, "/org/a11y/bus", A11Y, "GetAddress", &())
        .await
        .map_err(|_| NoSupportedSession)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::fs::DirBuilderExt;
    use std::os::unix::net::{SocketAddr, UnixListener};
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use zbus::Message;

    use crate::atspi::reply_fixture::ReplyFixture;

    mod accessibility_switch;

    static NEXT_BUS: AtomicUsize = AtomicUsize::new(0);
    const FIRST: &str = "/org/freedesktop/login1/session/first";
    const SECOND: &str = "/org/freedesktop/login1/session/second";
    const USER: &str = "/org/freedesktop/login1/user/fixture";
    const CALLER: u32 = u32::MAX;

    const DAEMON: &str = "org.freedesktop.DBus";
    const SERVICE: &str = ":1.42";
    const OTHER: &str = ":1.43";

    #[test]
    fn x11_peer_uid_must_be_the_session_user_and_not_root() {
        assert_eq!(require_x11_peer_uid(1001, 1001), Ok(()));
        assert_eq!(require_x11_peer_uid(1002, 1001), Err(NoSupportedSession));
        assert_eq!(
            require_x11_peer_uid(0, 1001),
            Err(SessionRefusal::RootX11Server)
        );
    }

    #[test]
    fn a_display_server_may_run_as_this_account_or_as_root_only() {
        let own = crate::bridge::read_effective_uid();
        let root = if own == 0 {
            DisplayOwner::ThisAccount
        } else {
            DisplayOwner::Root
        };
        for (uid, expected) in [
            (own, Some(DisplayOwner::ThisAccount)),
            (0, Some(root)),
            (own + 1, None),
        ] {
            let peer = PeerCredentials {
                pid: 1,
                uid,
                gid: 0,
            };
            assert_eq!(display_owner(&peer), expected, "{uid}");
        }
    }

    async fn reply_owner(fixture: &mut ReplyFixture, name: &str, sender: &str, owner: &str) {
        let request = fixture.request(DAEMON, "GetNameOwner").await;
        assert_eq!(request.body().deserialize::<String>().unwrap(), name);
        fixture.reply(
            Message::method_return(&request.header())
                .sender(sender)
                .build(&owner)
                .unwrap(),
        );
    }

    async fn assert_discovery_rejects_owner(sender: &str, owner: &str) {
        let (connection, mut fixture) = ReplyFixture::new().await;
        let discovery = manager_environment(Some(&connection));
        let answer = reply_owner(&mut fixture, SYSTEMD, sender, owner);
        assert_eq!(tokio::join!(discovery, answer).0, Err(NoSupportedSession));
        fixture.assert_no_request();

        let discovery = accessibility_address_on(&connection);
        let answer = reply_owner(&mut fixture, A11Y, sender, owner);
        assert_eq!(tokio::join!(discovery, answer).0, Err(NoSupportedSession));
        fixture.assert_no_request();
    }

    #[tokio::test]
    async fn discovery_rejects_unattributed_name_owners() {
        assert_discovery_rejects_owner(OTHER, SERVICE).await;
    }

    #[tokio::test]
    async fn discovery_rejects_non_unique_name_owners() {
        assert_discovery_rejects_owner(DAEMON, DAEMON).await;
    }

    #[tokio::test]
    async fn discovery_uses_only_the_resolved_owners_environment_and_address() {
        let (connection, mut fixture) = ReplyFixture::new().await;
        for sender in [Some(OTHER), None, Some(SERVICE)] {
            let discovery = manager_environment(Some(&connection));
            let answer = async {
                reply_owner(&mut fixture, SYSTEMD, DAEMON, SERVICE).await;
                let request = fixture.request(SERVICE, "Get").await;
                let header = request.header();
                let reply = Message::method_return(&header);
                let reply = match sender {
                    Some(sender) => reply.sender(sender),
                    None => reply,
                };
                let value = zbus::Variant::from(vec!["DISPLAY=:42"]);
                fixture.reply(reply.build(&value).unwrap());
            };
            let (environment, ()) = tokio::join!(discovery, answer);
            if sender == Some(SERVICE) {
                assert_eq!(environment.unwrap().unwrap()["DISPLAY"], ":42");
            } else {
                assert_eq!(
                    environment,
                    Err(NoSupportedSession),
                    "Environment from {sender:?}"
                );
            }

            let discovery = accessibility_address_on(&connection);
            let answer = async {
                reply_owner(&mut fixture, A11Y, DAEMON, SERVICE).await;
                let request = fixture.request(SERVICE, "GetAddress").await;
                let header = request.header();
                let reply = Message::method_return(&header);
                let reply = match sender {
                    Some(sender) => reply.sender(sender),
                    None => reply,
                };
                fixture.reply(reply.build(&"fixture address").unwrap());
            };
            let (address, ()) = tokio::join!(discovery, answer);
            if sender == Some(SERVICE) {
                assert_eq!(address.as_deref(), Ok("fixture address"));
            } else {
                assert_eq!(
                    address,
                    Err(NoSupportedSession),
                    "GetAddress from {sender:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_manager_environment_with_a_malformed_or_repeated_entry_is_refused() {
        for entries in [
            vec!["DISPLAY=:42", "broken"],
            vec!["DISPLAY=:1", "DISPLAY=:2"],
        ] {
            let (connection, mut fixture) = ReplyFixture::new().await;
            let discovery = manager_environment(Some(&connection));
            let answer = async {
                reply_owner(&mut fixture, SYSTEMD, DAEMON, SERVICE).await;
                let request = fixture.request(SERVICE, "Get").await;
                fixture.reply(
                    Message::method_return(&request.header())
                        .sender(SERVICE)
                        .build(&zbus::Variant::from(entries))
                        .unwrap(),
                );
            };
            assert_eq!(tokio::join!(discovery, answer).0, Err(NoSupportedSession));
        }
    }

    #[tokio::test]
    async fn logind_fallback_requires_an_attributed_method_error() {
        let (connection, mut fixture) = ReplyFixture::new().await;
        for sender in [Some(OTHER), None, Some(SERVICE)] {
            let discovery = selected_session(&connection, SERVICE, 42, 43);
            let answer = async {
                let request = fixture.request(SERVICE, "GetSessionByPID").await;
                let header = request.header();
                let reply = Message::error(&header, "org.freedesktop.login1.NoSessionForPID");
                let reply = match sender {
                    Some(sender) => reply.sender(sender),
                    None => reply,
                };
                fixture.reply(reply.build(&"no session").unwrap());
                if sender == Some(SERVICE) {
                    let user = fixture.request(SERVICE, "GetUser").await;
                    fixture.reply(
                        Message::method_return(&user.header())
                            .sender(SERVICE)
                            .build(&path(USER))
                            .unwrap(),
                    );
                    let request = fixture.request(SERVICE, "Get").await;
                    let display = zbus::Variant::from(("first", path(FIRST)));
                    fixture.reply(
                        Message::method_return(&request.header())
                            .sender(SERVICE)
                            .build(&display)
                            .unwrap(),
                    );
                }
            };
            let (result, ()) = tokio::join!(discovery, answer);
            if sender == Some(SERVICE) {
                assert_eq!(result, Ok(path(FIRST)));
            } else {
                assert_eq!(result, Err(NoSupportedSession));
                fixture.assert_no_request();
            }
        }
    }

    struct Bus(Child);
    impl Bus {
        fn start(address: &str) -> Self {
            let mut child = Command::new("dbus-daemon")
                .args([
                    "--session",
                    "--nofork",
                    "--print-address=1",
                    &format!("--address={address}"),
                ])
                .stdout(Stdio::piped())
                .spawn()
                .expect("session tests require dbus-daemon");
            let mut line = String::new();
            BufReader::new(child.stdout.take().unwrap())
                .read_line(&mut line)
                .unwrap();
            assert!(!line.is_empty());
            Self(child)
        }
    }

    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[derive(Clone)]
    struct Seat {
        account: u32,
        active: bool,
        state: &'static str,
        kind: &'static str,
        display: &'static str,
        locked: Option<bool>,
    }

    struct Fixture {
        selected: Option<&'static str>,
        peer: Option<&'static str>,
        first: Seat,
        second: Seat,
        environment: Vec<String>,
    }

    type Shared = Arc<Mutex<Fixture>>;

    struct Logind(Shared, u32);
    #[derive(Debug, zbus::DBusError)]
    #[zbus(prefix = "org.freedesktop.login1")]
    enum SessionError {
        NoSessionForPID,
    }

    fn path(s: &str) -> OwnedObjectPath {
        OwnedObjectPath::try_from(s.to_owned()).unwrap()
    }

    #[zbus::interface(name = "org.freedesktop.login1.Manager")]
    impl Logind {
        #[zbus(name = "GetSessionByPID")]
        fn get_session_by_pid(&self, pid: u32) -> Result<OwnedObjectPath, SessionError> {
            let fixture = self.0.lock().unwrap();
            let selected = if pid == CALLER {
                fixture.selected
            } else {
                fixture.peer
            };
            selected.map(path).ok_or(SessionError::NoSessionForPID)
        }
        fn get_user(&self, uid: u32) -> OwnedObjectPath {
            assert_eq!(uid, self.1);
            path(USER)
        }
        fn list_sessions(&self) -> Vec<ListedSession> {
            let fixture = self.0.lock().unwrap();
            [
                (FIRST, "first", fixture.first.account),
                (SECOND, "second", fixture.second.account),
            ]
            .map(|(p, id, account)| {
                (
                    id.into(),
                    account,
                    "fixture".into(),
                    "seat0".into(),
                    path(p),
                )
            })
            .into()
        }
    }

    struct User;
    #[zbus::interface(name = "org.freedesktop.login1.User")]
    impl User {
        #[zbus(property)]
        fn display(&self) -> (String, OwnedObjectPath) {
            ("first".into(), path(FIRST))
        }
    }

    struct LoginSession(Shared, fn(&Fixture) -> &Seat);
    impl LoginSession {
        fn seat(&self) -> Seat {
            (self.1)(&self.0.lock().unwrap()).clone()
        }
    }
    #[zbus::interface(name = "org.freedesktop.login1.Session")]
    impl LoginSession {
        #[zbus(property)]
        fn active(&self) -> bool {
            self.seat().active
        }
        #[zbus(property)]
        fn state(&self) -> &str {
            self.seat().state
        }
        #[zbus(property, name = "Type")]
        fn kind(&self) -> &str {
            self.seat().kind
        }
        #[zbus(property)]
        fn display(&self) -> &str {
            self.seat().display
        }
        #[zbus(property)]
        fn locked_hint(&self) -> zbus::fdo::Result<bool> {
            self.seat()
                .locked
                .ok_or_else(|| zbus::fdo::Error::Failed("unreadable".into()))
        }
    }

    struct Manager(Shared);
    #[zbus::interface(name = "org.freedesktop.systemd1.Manager")]
    impl Manager {
        #[zbus(property)]
        fn environment(&self) -> Vec<String> {
            self.0.lock().unwrap().environment.clone()
        }
    }

    struct BusLocator(String);
    #[zbus::interface(name = "org.a11y.Bus")]
    impl BusLocator {
        fn get_address(&self, #[zbus(header)] header: zbus::message::Header<'_>) -> String {
            assert!(matches!(
                header.destination(),
                Some(zbus::names::BusName::Unique(_))
            ));
            self.0.clone()
        }
    }

    /// The accounts are named by the display's number, whichever way the session
    /// writes it. A computer without logind gives no answer.
    #[tokio::test]
    async fn logind_names_the_accounts_that_have_a_display() {
        const OURS: u32 = 1001;
        const OTHERS: u32 = 1002;
        let address = format!(
            "unix:abstract=ck-display-accounts-{}-{}",
            std::process::id(),
            NEXT_BUS.fetch_add(1, Ordering::Relaxed)
        );
        let _bus = Bus::start(&address);
        let connection = connect(&address).await.unwrap();
        assert_eq!(accounts_of_display_on(&connection, 7).await, None);

        let first = Seat {
            account: OTHERS,
            active: true,
            state: "active",
            kind: "x11",
            display: ":7.0",
            locked: Some(false),
        };
        let second = Seat {
            account: OURS,
            ..first.clone()
        };
        let state = Arc::new(Mutex::new(Fixture {
            selected: None,
            peer: None,
            first,
            second,
            environment: vec![],
        }));
        let services = Builder::address(address.as_str())
            .name(LOGIN)
            .serve_at(LOGIN_PATH, Logind(state.clone(), OURS))
            .serve_at(FIRST, LoginSession(state.clone(), |f| &f.first))
            .serve_at(SECOND, LoginSession(state.clone(), |f| &f.second))
            .build()
            .await
            .unwrap();
        for (display, accounts) in [
            (":7", vec![OTHERS, OURS]),
            (":7.1", vec![OTHERS, OURS]),
            // `startx` leaves the session without a display name.
            ("", vec![OTHERS]),
            (":70", vec![OTHERS]),
            ("localhost:7.0", vec![OTHERS]),
        ] {
            state.lock().unwrap().second.display = display;
            assert_eq!(
                accounts_of_display_on(&connection, 7).await,
                Some(accounts),
                "{display}"
            );
        }
        assert_eq!(accounts_of_display_on(&connection, 0).await, Some(vec![]));

        // After a user switch, the account that left still has a closing session
        // with the same display. A session in the background isn't closing.
        for (session, accounts) in [("closing", vec![OTHERS]), ("online", vec![OTHERS, OURS])] {
            {
                let second = &mut state.lock().unwrap().second;
                second.display = ":7";
                second.state = session;
            }
            assert_eq!(
                accounts_of_display_on(&connection, 7).await,
                Some(accounts),
                "{session}"
            );
        }

        // A session that ended after it was listed doesn't hide the others.
        state.lock().unwrap().second.display = ":7";
        services
            .object_server()
            .remove::<LoginSession, _>(FIRST)
            .await
            .unwrap();
        assert_eq!(
            accounts_of_display_on(&connection, 7).await,
            Some(vec![OURS])
        );
    }

    #[tokio::test]
    async fn selects_and_revalidates_the_session_with_private_bus_doubles() {
        let prefix = format!(
            "ck-desktop-{}-{}",
            std::process::id(),
            NEXT_BUS.fetch_add(1, Ordering::Relaxed)
        );
        let directory = PathBuf::from("/tmp").join(&prefix);
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .unwrap();
        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let directory = TempDir(directory);
        let sockets = SocketPaths {
            runtime: &directory.0,
            x11: &directory.0,
        };
        let wayland = tokio::net::UnixListener::bind(directory.0.join("wayland-0")).unwrap();
        let accept = tokio::spawn(async move { while wayland.accept().await.is_ok() {} });
        let x11_path = directory.0.join("X1");
        let x11_address = format!("unix:path={}", x11_path.display());
        let x11 = Bus::start(&x11_address);
        let abstract_name = directory.0.join("X2");
        let _abstract_only = UnixListener::bind_addr(
            &SocketAddr::from_abstract_name(abstract_name.as_os_str().as_bytes()).unwrap(),
        )
        .unwrap();
        let address = format!("unix:abstract={prefix}-logind");
        let accessibility = format!("unix:abstract={prefix}-a11y");
        let _manager_bus = Bus::start(&address);
        let accessibility_daemon = Bus::start(&accessibility);
        // SAFETY: geteuid has no arguments and returns this process's uid.
        let uid = unsafe { libc::geteuid() };
        let x11_env = vec![
            "DISPLAY=:1".into(),
            "XDG_SESSION_TYPE=x11".into(),
            format!("DBUS_SESSION_BUS_ADDRESS={address}"),
        ];
        let first = Seat {
            account: uid,
            active: true,
            state: "active",
            kind: "x11",
            display: ":1",
            locked: Some(false),
        };
        let second = Seat {
            active: false,
            display: ":2",
            ..first.clone()
        };
        let state = Arc::new(Mutex::new(Fixture {
            selected: Some(FIRST),
            peer: Some(FIRST),
            first,
            second,
            environment: x11_env.clone(),
        }));
        let _services = Builder::address(address.as_str())
            .name(LOGIN)
            .name(SYSTEMD)
            .name("org.a11y.Bus")
            .serve_at(LOGIN_PATH, Logind(state.clone(), uid))
            .serve_at("/org/freedesktop/systemd1", Manager(state.clone()))
            .serve_at(FIRST, LoginSession(state.clone(), |f| &f.first))
            .serve_at(SECOND, LoginSession(state.clone(), |f| &f.second))
            .serve_at(USER, User)
            .serve_at("/org/a11y/bus", BusLocator(accessibility.clone()))
            .build()
            .await
            .unwrap();
        let connection = connect(&address).await.unwrap();
        let (_, selected) = resolve_bound_on(
            &connection,
            Some(&connection),
            uid,
            CALLER,
            &sockets,
            Environment::new,
            false,
        )
        .await
        .unwrap();
        let server = selected
            .bind_x11_display(&X11ProofCache::default())
            .await
            .unwrap();
        assert_eq!(
            selected
                .cached_x11_server(&X11ProofCache::default())
                .unwrap()
                .as_ref(),
            Some(&server)
        );
        assert_eq!(selected.active_and_locked().await, Ok((true, false)));
        state.lock().unwrap().first.locked = Some(true);
        assert_eq!(selected.active_and_locked().await, Ok((true, true)));
        state.lock().unwrap().first.active = false;
        assert_eq!(selected.active_and_locked().await, Ok((false, true)));
        state.lock().unwrap().first.locked = None;
        assert_eq!(selected.active_and_locked().await, Err(NoSupportedSession));
        {
            let mut fixture = state.lock().unwrap();
            fixture.first.active = true;
            fixture.first.locked = Some(false);
        }
        let resolve = |require| {
            resolve_on(
                &connection,
                Some(&connection),
                uid,
                CALLER,
                &sockets,
                || panic!("the reachable manager's environment must win"),
                require,
            )
        };
        let first_bus = resolve(true).await.unwrap().accessibility.unwrap();
        assert_eq!(first_bus.address, accessibility);
        drop(accessibility_daemon);
        assert_eq!(resolve(true).await, Err(NoSupportedSession));
        assert!(
            resolve(false).await.unwrap().accessibility.is_none(),
            "launch has no a11y dependency"
        );
        let _replacement = Bus::start(&accessibility);
        assert_ne!(
            resolve(true).await.unwrap().accessibility.unwrap().id,
            first_bus.id
        );

        state.lock().unwrap().selected = None;
        assert_eq!(
            resolve(false).await.unwrap().id,
            "first",
            "outside-session service uses User.Display"
        );
        state.lock().unwrap().selected = Some(FIRST);
        state.lock().unwrap().second.active = true;
        assert_eq!(resolve(false).await, Err(NoSupportedSession));
        state.lock().unwrap().second.state = "closing";
        assert_eq!(resolve(false).await.unwrap().id, "first");
        state.lock().unwrap().second.active = false;
        state.lock().unwrap().second.state = "online";
        state.lock().unwrap().environment[0] = "DISPLAY=:2".into();
        assert_eq!(
            resolve(false).await,
            Err(NoSupportedSession),
            "inactive session owns these endpoints"
        );
        {
            let mut f = state.lock().unwrap();
            f.peer = Some(FIRST);
            f.environment[0] = "DISPLAY=:1.0".into();
        }
        assert_eq!(
            resolve(false).await,
            Err(NoSupportedSession),
            "a non-empty logind Display must match exactly even with a peer in the session"
        );
        state.lock().unwrap().first.display = "";
        let (_, empty_display) = resolve_bound_on(
            &connection,
            Some(&connection),
            uid,
            CALLER,
            &sockets,
            Environment::new,
            false,
        )
        .await
        .unwrap();
        let unproven = X11ProofCache::default();
        assert!(empty_display
            .cached_x11_server(&unproven)
            .unwrap()
            .is_none());
        assert_eq!(
            empty_display.bind_x11_display(&unproven).await,
            Err(NoSupportedSession),
            "the same-session test executable cannot prove an empty logind Display"
        );
        state.lock().unwrap().environment[0] = "DISPLAY=:1".into();
        assert_eq!(resolve(false).await, Err(NoSupportedSession));
        assert_eq!(
            resolve_on(
                &connection,
                None,
                uid,
                CALLER,
                &sockets,
                || Environment::from([("DISPLAY".into(), ":1".into())]),
                false,
            )
            .await,
            Err(NoSupportedSession),
            "process DISPLAY cannot replace the manager reading when logind Display is empty"
        );
        for display in ["localhost:1", "unix:1", "unix/:1", ":1.", ":+1", ":3"] {
            state.lock().unwrap().environment[0] = format!("DISPLAY={display}");
            assert_eq!(resolve(false).await, Err(NoSupportedSession), "{display}");
        }
        state.lock().unwrap().environment[0] = "DISPLAY=:2".into();
        assert_eq!(
            resolve(false).await,
            Err(NoSupportedSession),
            "an abstract listener is no substitute for the filesystem socket"
        );
        state.lock().unwrap().environment = x11_env.clone();
        state.lock().unwrap().peer = Some(SECOND);
        assert_eq!(
            resolve(false).await,
            Err(NoSupportedSession),
            "the peer belongs to a different session"
        );
        state.lock().unwrap().peer = None;
        assert_eq!(
            resolve(false).await,
            Err(NoSupportedSession),
            "logind could not read the peer's session"
        );
        state.lock().unwrap().first.display = ":1";
        state.lock().unwrap().environment = x11_env.clone();
        assert_eq!(
            resolve(false).await,
            Err(NoSupportedSession),
            "set Display also requires a session peer"
        );
        state.lock().unwrap().peer = Some(FIRST);

        drop(x11);
        if x11_path.exists() {
            std::fs::remove_file(&x11_path).unwrap();
        }
        let _restarted = Bus::start(&x11_address);
        assert!(matches!(
            crate::x11::Connection::open_proven(&server),
            Err(crate::x11::Error::SessionUnproven),
        ));
        state.lock().unwrap().peer = Some(SECOND);
        assert_eq!(
            resolve(false).await,
            Err(NoSupportedSession),
            "a restart does not reuse the original logind check"
        );
        state.lock().unwrap().peer = Some(FIRST);
        let (_, new_selection) = resolve_bound_on(
            &connection,
            Some(&connection),
            uid,
            CALLER,
            &sockets,
            Environment::new,
            false,
        )
        .await
        .unwrap();
        assert_ne!(
            new_selection
                .bind_x11_display(&X11ProofCache::default())
                .await
                .unwrap(),
            server
        );

        state.lock().unwrap().environment[1] = "XDG_SESSION_TYPE=wayland".into();
        assert_eq!(resolve(false).await, Err(NoSupportedSession));
        state.lock().unwrap().environment = x11_env.clone();
        state
            .lock()
            .unwrap()
            .environment
            .push("WAYLAND_DISPLAY=wayland-0".into());
        assert_eq!(resolve(false).await, Err(NoSupportedSession));
        state.lock().unwrap().environment = x11_env.clone();
        state.lock().unwrap().first.locked = None;
        assert_eq!(resolve(false).await, Err(NoSupportedSession));
        state.lock().unwrap().first.locked = Some(true);
        assert!(resolve(false).await.unwrap().locked);
        state.lock().unwrap().first.active = false;
        assert_eq!(resolve(false).await, Err(NoSupportedSession));

        {
            let mut f = state.lock().unwrap();
            f.second = Seat {
                account: uid,
                active: true,
                state: "active",
                kind: "wayland",
                display: "",
                locked: Some(false),
            };
            f.selected = Some(SECOND);
            f.environment = vec!["DISPLAY=:1".into(), "XDG_SESSION_TYPE=wayland".into()];
            f.peer = Some(SECOND);
        }
        assert_eq!(
            resolve(false).await,
            Err(NoSupportedSession),
            "Wayland cannot use the empty-Display X11 fallback in place of its own socket"
        );
        {
            let mut f = state.lock().unwrap();
            f.environment = vec![
                "WAYLAND_DISPLAY=wayland-0".into(),
                "DISPLAY=:3".into(),
                "XDG_SESSION_TYPE=wayland".into(),
                format!("DBUS_SESSION_BUS_ADDRESS={address}"),
            ];
            f.peer = Some(FIRST);
        }
        assert_eq!(resolve(true).await, Err(NoSupportedSession));
        state.lock().unwrap().peer = Some(SECOND);
        let found = resolve(true).await.unwrap();
        assert_eq!(
            (found.id.as_str(), found.kind),
            ("second", SessionKind::Wayland)
        );
        assert_eq!(
            found.environment["DISPLAY"], ":3",
            "Xwayland does not select the X11 route"
        );

        // GNOME and Plasma: the display server is a service of the account, so
        // logind names no session for it.
        state.lock().unwrap().peer = None;
        assert_eq!(
            resolve(true).await,
            Err(NoSupportedSession),
            "a display server without a session doesn't count for another session"
        );
        {
            let mut f = state.lock().unwrap();
            f.first = f.second.clone();
            f.second.active = false;
            f.selected = None;
        }
        let found = resolve(true).await.unwrap();
        assert_eq!(
            (found.id.as_str(), found.kind),
            ("first", SessionKind::Wayland)
        );
        accept.abort();
    }
}
