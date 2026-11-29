//! AT-SPI messages on the discovered accessibility bus. Never activates a
//! service, enables accessibility, or uses a well-known name for an app.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use serde::Serialize;
use tokio::net::UnixStream;
use zbus::address::transport::UnixSocket;
use zbus::address::Transport;
use zbus::{connection::Builder, Connection, DynamicType, OwnedObjectPath, OwnedVariant};

use crate::bridge::PidFd;
use crate::identity::{IdentityReader, PidNamespace, ProcessDirectory, Refusal, VerifiedApp};
use crate::session::AccessibilityBus;

const DBUS: &str = "org.freedesktop.DBus";
const REGISTRY: &str = "org.a11y.atspi.Registry";
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const TEXT: &str = "org.a11y.atspi.Text";
const EDITABLE: &str = "org.a11y.atspi.EditableText";
const ACTION: &str = "org.a11y.atspi.Action";
pub const ROOT: &str = "/org/a11y/atspi/accessible/root";

pub type Attributes = HashMap<String, String>;
type WireObject = (String, OwnedObjectPath);

#[cfg(feature = "atspi-test-support")]
pub mod fixture;

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct Object {
    pub peer: String,
    pub path: String,
}

impl Object {
    fn from_wire((peer, path): WireObject, relative_to: &str) -> Option<Self> {
        if path.as_str() == "/org/a11y/atspi/null" {
            return None;
        }
        Some(Self {
            peer: if peer.is_empty() {
                relative_to.into()
            } else {
                peer
            },
            path: path.to_string(),
        })
    }

    pub fn is_unique(&self) -> bool {
        is_unique_name(&self.peer)
    }
}

fn is_unique_name(name: &str) -> bool {
    name.starts_with(':') && zbus::names::UniqueName::try_from(name).is_ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Stale,
    Unreadable,
    Timeout,
}

fn call_destination(destination: &str) -> Result<(), Error> {
    // zbus exposes reply headers through call_method, which does not take
    // NO_AUTO_START. Neither a unique name nor the bus daemon can be activated.
    if destination == DBUS || is_unique_name(destination) {
        Ok(())
    } else {
        Err(Error::Unreadable)
    }
}

fn reply_sender(destination: &str, sender: Option<&str>) -> Result<(), Error> {
    if sender == Some(destination) {
        Ok(())
    } else {
        Err(Error::Unreadable)
    }
}

/// Run a synchronous driver's query from a blocking worker so it cannot stall
/// the asynchronous request reader. The deadline covers the entire operation.
pub fn bounded<T>(
    deadline: Instant,
    work: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    let runtime = tokio::runtime::Handle::try_current().map_err(|_| Error::Unreadable)?;
    runtime.block_on(async move {
        tokio::time::timeout_at(deadline.into(), work)
            .await
            .map_err(|_| Error::Timeout)?
    })
}

#[derive(Clone, Debug)]
pub struct Bus(Connection, DaemonPeer, Arc<DaemonProcess>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaemonPeer {
    pub pid: u32,
    pub uid: u32,
    pub generation: String,
}

#[derive(Debug)]
struct DaemonProcess {
    dir: ProcessDirectory,
    pidfd: Option<PidFd>,
}

fn socket_pidfd(reading: io::Result<PidFd>) -> Result<Option<PidFd>, Refusal> {
    match reading {
        Ok(pidfd) => Ok(Some(pidfd)),
        // Older kernels do not implement SO_PEERPIDFD. Keep the directory
        // and the generation checks even when we cannot bind it to the socket.
        Err(error) if error.raw_os_error() == Some(libc::ENOPROTOOPT) => Ok(None),
        Err(_) => Err(Refusal::StaleReference),
    }
}

impl DaemonProcess {
    fn open(socket: BorrowedFd<'_>, pid: u32) -> Result<Self, Refusal> {
        Self::bind(pid, socket_pidfd(PidFd::open_peer(socket))?)
    }

    fn bind(pid: u32, pidfd: Option<PidFd>) -> Result<Self, Refusal> {
        let dir = ProcessDirectory::open(pid)?;
        let process = Self { dir, pidfd };
        // fdinfo and /proc/<pid> use the same procfs mount. A live pidfd that
        // names this slot after open rules out reuse before the directory was held.
        if let Some(pidfd) = &process.pidfd {
            let observed = pidfd.read_pid().map_err(|_| Refusal::StaleReference)?;
            if observed.and_then(|pid| u32::try_from(pid).ok()) != Some(pid) {
                return Err(Refusal::StaleReference);
            }
            process.check_live()?;
        }
        Ok(process)
    }

    fn check_live(&self) -> Result<(), Refusal> {
        if let Some(pidfd) = &self.pidfd {
            if pidfd.read_ready().map_err(|_| Refusal::StaleReference)? {
                return Err(Refusal::StaleReference);
            }
        }
        Ok(())
    }

    fn read<T>(
        &self,
        read: impl FnOnce(&ProcessDirectory) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        self.check_live()?;
        let result = read(&self.dir)?;
        self.check_live()?;
        Ok(result)
    }
}

impl Bus {
    pub async fn identify(address: &str) -> Result<AccessibilityBus, Error> {
        let bus = Self::open(address).await?;
        let id: String = bus.daemon("GetId", &()).await?;
        if id.is_empty() {
            return Err(Error::Unreadable);
        }
        Ok(AccessibilityBus {
            address: address.to_owned(),
            id,
            daemon: bus.1,
        })
    }

    pub async fn connect(selected: &AccessibilityBus) -> Result<Self, Error> {
        let bus = Self::open(&selected.address).await?;
        if bus.1 != selected.daemon {
            return Err(Error::Stale);
        }
        bus.check_id(&selected.id).await?;
        Ok(bus)
    }

    async fn open(address: &str) -> Result<Self, Error> {
        let address: zbus::Address = address.parse().map_err(|_| Error::Unreadable)?;
        let Transport::Unix(unix) = address.transport() else {
            return Err(Error::Unreadable);
        };
        let socket = match unix.path() {
            UnixSocket::File(path) => SocketAddr::from_pathname(path),
            UnixSocket::Abstract(name) => SocketAddr::from_abstract_name(name.as_bytes()),
            _ => return Err(Error::Unreadable),
        }
        .map_err(|_| Error::Unreadable)?;
        let stream = UnixStream::connect_addr(&socket.into())
            .await
            .map_err(|_| Error::Unreadable)?;
        // SO_PEERCRED must describe the stream that will carry GetConnectionCredentials.
        let credentials = stream.peer_cred().map_err(|_| Error::Unreadable)?;
        let pid = credentials
            .pid()
            .and_then(|pid| u32::try_from(pid).ok())
            .filter(|pid| *pid != 0)
            .ok_or(Error::Unreadable)?;
        let daemon = DaemonProcess::open(stream.as_fd(), pid).map_err(|_| Error::Unreadable)?;
        let peer = DaemonPeer {
            pid,
            uid: credentials.uid(),
            generation: daemon
                .read(ProcessDirectory::image_generation)
                .map_err(|_| Error::Unreadable)?,
        };
        let connection = Builder::unix_stream(stream.into_std().map_err(|_| Error::Unreadable)?)
            .build()
            .await
            .map_err(|_| Error::Unreadable)?;
        if address
            .guid()
            .is_some_and(|expected| expected != connection.server_guid().inner())
        {
            return Err(Error::Stale);
        }
        Ok(Self(connection, peer, Arc::new(daemon)))
    }

    pub fn daemon_peer(&self) -> &DaemonPeer {
        &self.1
    }

    pub fn read_daemon_generation(&self) -> Result<String, Error> {
        self.2
            .read(ProcessDirectory::image_generation)
            .map_err(|_| Error::Unreadable)
    }

    pub fn read_daemon_pid_namespace(&self) -> Result<PidNamespace, Refusal> {
        self.2.read(ProcessDirectory::read_pid_namespace)
    }

    pub fn read_daemon_identity(&self, identity: &IdentityReader) -> Result<VerifiedApp, Refusal> {
        self.2.read(|proc| identity.prove_in(proc))
    }

    pub async fn check_id(&self, expected: &str) -> Result<(), Error> {
        let id: String = self.daemon("GetId", &()).await?;
        if id == expected {
            Ok(())
        } else {
            Err(Error::Stale)
        }
    }

    async fn call<B, R>(
        &self,
        destination: &str,
        path: &str,
        interface: &str,
        method: &str,
        body: &B,
    ) -> Result<R, Error>
    where
        B: Serialize + DynamicType,
        R: for<'d> zbus::wire::DynamicDeserialize<'d>,
    {
        call_destination(destination)?;
        let reply = match self
            .0
            .call_method(Some(destination), path, Some(interface), method, body)
            .await
        {
            Ok(reply) => reply,
            Err(zbus::Error::MethodError(name, _, reply)) => {
                reply_sender(
                    destination,
                    reply.header().sender().map(|name| name.as_str()),
                )?;
                return Err(match name.as_str() {
                    "org.freedesktop.DBus.Error.NameHasNoOwner"
                    | "org.freedesktop.DBus.Error.ServiceUnknown"
                    | "org.freedesktop.DBus.Error.UnknownObject" => Error::Stale,
                    _ => Error::Unreadable,
                });
            }
            // An error without a raw, attributable reply cannot supply a reading.
            Err(_) => return Err(Error::Unreadable),
        };
        reply_sender(
            destination,
            reply.header().sender().map(|name| name.as_str()),
        )?;
        reply.body().deserialize().map_err(|_| Error::Unreadable)
    }

    async fn daemon<B, R>(&self, method: &str, body: &B) -> Result<R, Error>
    where
        B: Serialize + DynamicType,
        R: for<'d> zbus::wire::DynamicDeserialize<'d>,
    {
        self.call(DBUS, "/org/freedesktop/DBus", DBUS, method, body)
            .await
    }

    async fn object<B, R>(
        &self,
        object: &Object,
        interface: &str,
        method: &str,
        body: &B,
    ) -> Result<R, Error>
    where
        B: Serialize + DynamicType,
        R: for<'d> zbus::wire::DynamicDeserialize<'d>,
    {
        if !object.is_unique() {
            return Err(Error::Unreadable);
        }
        self.call(&object.peer, &object.path, interface, method, body)
            .await
    }

    async fn property<T: TryFrom<OwnedVariant>>(
        &self,
        object: &Object,
        interface: &str,
        name: &str,
    ) -> Result<T, Error> {
        let value: OwnedVariant = self
            .object(
                object,
                "org.freedesktop.DBus.Properties",
                "Get",
                &(interface, name),
            )
            .await?;
        T::try_from(value).map_err(|_| Error::Unreadable)
    }

    pub async fn applications(&self) -> Result<Vec<Object>, Error> {
        let registry = Object {
            peer: self.daemon("GetNameOwner", &(REGISTRY,)).await?,
            path: ROOT.into(),
        };
        let roots: Vec<WireObject> = self
            .object(&registry, ACCESSIBLE, "GetChildren", &())
            .await?;
        Ok(roots
            .into_iter()
            .filter_map(|root| Object::from_wire(root, ""))
            .filter(|root| root.is_unique() && root.path == ROOT)
            .collect())
    }

    pub async fn pid(&self, object: &Object) -> Result<u32, Error> {
        if !object.is_unique() {
            return Err(Error::Unreadable);
        }
        let mut credentials: HashMap<String, OwnedVariant> = match self
            .daemon("GetConnectionCredentials", &(&object.peer,))
            .await
        {
            Ok(credentials) => credentials,
            Err(error) => {
                // Daemons can use different error names for missing
                // credentials. Only absence of the unique name proves
                // that the bound peer is gone.
                let owned: bool = self.daemon("NameHasOwner", &(&object.peer,)).await?;
                return Err(if owned { error } else { Error::Stale });
            }
        };
        credentials
            .remove("ProcessID")
            .and_then(|pid| u32::try_from(pid).ok())
            .filter(|pid| *pid != 0)
            .ok_or(Error::Unreadable)
    }

    pub async fn children(&self, object: &Object) -> Result<Vec<Option<Object>>, Error> {
        let children: Vec<WireObject> = self.object(object, ACCESSIBLE, "GetChildren", &()).await?;
        Ok(children
            .into_iter()
            .map(|child| Object::from_wire(child, &object.peer))
            .collect())
    }

    pub async fn parent(&self, object: &Object) -> Result<Option<Object>, Error> {
        let value: OwnedVariant = self.property(object, ACCESSIBLE, "Parent").await?;
        let value = WireObject::try_from(value).map_err(|_| Error::Unreadable)?;
        Ok(Object::from_wire(value, &object.peer))
    }

    pub async fn name(&self, object: &Object) -> Result<String, Error> {
        self.property(object, ACCESSIBLE, "Name").await
    }

    pub async fn role(&self, object: &Object) -> Result<(u32, String), Error> {
        let raw = self.object(object, ACCESSIBLE, "GetRole", &()).await?;
        let name: String = self.object(object, ACCESSIBLE, "GetRoleName", &()).await?;
        if raw == 0 || name.is_empty() {
            return Err(Error::Unreadable);
        }
        Ok((raw, name))
    }

    pub async fn attributes(&self, object: &Object) -> Result<Attributes, Error> {
        self.object(object, ACCESSIBLE, "GetAttributes", &()).await
    }

    pub async fn state(&self, object: &Object) -> Result<Vec<u32>, Error> {
        self.object(object, ACCESSIBLE, "GetState", &()).await
    }

    pub async fn interfaces(&self, object: &Object) -> Result<Vec<String>, Error> {
        self.object(object, ACCESSIBLE, "GetInterfaces", &()).await
    }

    pub async fn screen_extents(&self, object: &Object) -> Result<(i32, i32, i32, i32), Error> {
        self.object(object, "org.a11y.atspi.Component", "GetExtents", &(0_u32,))
            .await
    }

    pub async fn accessible_at_screen_point(
        &self,
        object: &Object,
        point: (i32, i32),
    ) -> Result<Option<Object>, Error> {
        let child: WireObject = self
            .object(
                object,
                "org.a11y.atspi.Component",
                "GetAccessibleAtPoint",
                &(point.0, point.1, 0_u32),
            )
            .await?;
        Ok(Object::from_wire(child, &object.peer))
    }

    pub async fn action_names(&self, object: &Object) -> Result<Vec<String>, Error> {
        let count: i32 = self.property(object, ACTION, "NActions").await?;
        if !(0..=64).contains(&count) {
            return Err(Error::Unreadable);
        }
        // GTK localizes the bulk GetActions labels and may omit actions from
        // that list. GetName reads the name at the index used by DoAction.
        let mut names = Vec::new();
        for index in 0..count {
            names.push(self.object(object, ACTION, "GetName", &(index,)).await?);
        }
        Ok(names)
    }

    pub async fn action(&self, object: &Object, index: i32) -> Result<bool, Error> {
        self.object(object, ACTION, "DoAction", &(index,)).await
    }

    pub async fn text(&self, object: &Object) -> Result<String, Error> {
        // GTK's editable-text reader clamps a negative end offset to zero.
        // Ask for the actual character range on the same accessible object.
        let end: i32 = self.property(object, TEXT, "CharacterCount").await?;
        let length = usize::try_from(end).map_err(|_| Error::Unreadable)?;
        let text: String = self.object(object, TEXT, "GetText", &(0_i32, end)).await?;
        let current_end: i32 = self.property(object, TEXT, "CharacterCount").await?;
        if current_end != end || text.chars().count() != length {
            // A field that grew during the read might have returned only the
            // old prefix. Do not use a partial string to confirm a write.
            return Err(Error::Unreadable);
        }
        Ok(text)
    }

    pub async fn selection(&self, object: &Object) -> Result<(i32, i32), Error> {
        let count: i32 = self.object(object, TEXT, "GetNSelections", &()).await?;
        match count {
            0 => {
                let caret: i32 = self.property(object, TEXT, "CaretOffset").await?;
                Ok((caret, caret))
            }
            1 => self.object(object, TEXT, "GetSelection", &(0_i32,)).await,
            _ => Err(Error::Unreadable),
        }
    }

    pub async fn set_text(&self, object: &Object, text: &str) -> Result<bool, Error> {
        self.object(object, EDITABLE, "SetTextContents", &(text,))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_non_activatable_destinations_are_called() {
        for valid in [DBUS, ":1.42"] {
            assert_eq!(call_destination(valid), Ok(()));
        }
        for invalid in [REGISTRY, "org.example.App", ":", ":bogus name", ""] {
            assert_eq!(call_destination(invalid), Err(Error::Unreadable));
        }
    }

    #[test]
    fn a_reply_requires_the_exact_destination_as_sender() {
        for (destination, other) in [(DBUS, ":1.42"), (":1.42", ":1.43"), (":1.42", DBUS)] {
            assert_eq!(reply_sender(destination, Some(destination)), Ok(()));
            assert_eq!(
                reply_sender(destination, Some(other)),
                Err(Error::Unreadable)
            );
            assert_eq!(reply_sender(destination, None), Err(Error::Unreadable));
        }
    }

    #[test]
    fn only_a_kernel_without_peer_pidfd_uses_generation_fallback() {
        assert!(
            socket_pidfd(Err(io::Error::from_raw_os_error(libc::ENOPROTOOPT)))
                .unwrap()
                .is_none()
        );
        for code in [libc::EPERM, libc::EINVAL] {
            assert_eq!(
                socket_pidfd(Err(io::Error::from_raw_os_error(code))).unwrap_err(),
                Refusal::StaleReference
            );
        }
        let pid = std::process::id();
        let process = DaemonProcess::bind(pid, None).unwrap();
        assert_eq!(
            process.read(ProcessDirectory::image_generation).unwrap(),
            crate::identity::process_image_generation(pid).unwrap()
        );
    }

    #[cfg(feature = "atspi-test-support")]
    #[tokio::test]
    #[ignore = "requires a native Linux kernel with SO_PEERPIDFD and dbus-daemon"]
    async fn native_daemon_process_is_bound_to_the_socket_peer() {
        let fixture = fixture::TestAtspiBus::start().await;
        let bus = Bus::connect(&fixture.selected).await.unwrap();
        let pid = fixture.daemon_pid();
        let pidfd = bus.2.pidfd.as_ref().expect("native socket peer pidfd");
        assert_eq!(pidfd.read_pid().unwrap(), Some(i32::try_from(pid).unwrap()));
        assert_eq!(
            bus.read_daemon_generation().unwrap(),
            bus.daemon_peer().generation
        );
        assert_eq!(
            bus.read_daemon_pid_namespace().unwrap(),
            crate::identity::read_current_pid_namespace().unwrap()
        );

        let other_pid = std::process::id();
        let other = PidFd::open_process(other_pid).unwrap();
        assert_eq!(
            DaemonProcess::bind(pid, Some(other)).unwrap_err(),
            Refusal::StaleReference
        );
        drop(fixture);
        assert_eq!(bus.2.check_live(), Err(Refusal::StaleReference));
    }

    #[tokio::test]
    async fn tcp_atspi_address_is_refused_before_connecting() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = format!(
            "tcp:host=127.0.0.1,port={}",
            listener.local_addr().unwrap().port()
        );
        tokio::select! {
            result = Bus::identify(&addr) => assert_eq!(result, Err(Error::Unreadable)),
            accepted = listener.accept() => panic!("unexpected TCP connection: {accepted:?}"),
        }
    }
}
