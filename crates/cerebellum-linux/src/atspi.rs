//! AT-SPI messages on the discovered accessibility bus. Never activates a
//! service, enables accessibility, or uses a well-known name for an app.

use std::collections::HashMap;
use std::future::{poll_fn, Future};
use std::io;
use std::os::fd::AsFd;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::SocketAddr;
use std::sync::Arc;
use std::task::Poll;
use std::time::Instant;

use serde::Serialize;
use tokio::net::UnixStream;
use zbus::address::transport::UnixSocket;
use zbus::address::Transport;
use zbus::{connection::Builder, Connection, DynamicType, OwnedObjectPath, OwnedVariant};

#[cfg(all(test, feature = "atspi-test-support"))]
use crate::bridge::PidFd;
#[cfg(test)]
use crate::identity::socket_pidfd;
use crate::identity::{
    IdentityReader, PidNamespace, ProcessDirectory, Refusal, SocketPeerProcess, VerifiedApp,
};
use crate::session::AccessibilityBus;

const DBUS: &str = "org.freedesktop.DBus";
const REGISTRY: &str = "org.a11y.atspi.Registry";
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const COLLECTION: &str = "org.a11y.atspi.Collection";
const TEXT: &str = "org.a11y.atspi.Text";
const EDITABLE: &str = "org.a11y.atspi.EditableText";
const ACTION: &str = "org.a11y.atspi.Action";
pub const ROOT: &str = "/org/a11y/atspi/accessible/root";

mod focus_history;
pub use focus_history::{FloorChanges, FocusHistory, FocusReading};

pub type Attributes = HashMap<String, String>;
type WireObject = (String, OwnedObjectPath);
type CollectionRule = (
    Vec<i32>,
    i32,
    Attributes,
    i32,
    Vec<i32>,
    i32,
    Vec<String>,
    i32,
    bool,
);
pub const STATE_FOCUSED: usize = 12;
/// Each node needs two calls; one batch can have at most 64 calls in flight.
pub const MAX_TREE_BATCH_NODES: usize = 32;

#[cfg(feature = "atspi-test-support")]
pub mod fixture;

#[cfg(test)]
pub(crate) mod reply_fixture;

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct Object {
    pub peer: String,
    pub path: String,
}

pub struct TreeNodeReading {
    pub state: Vec<u32>,
    pub children: Vec<Option<Object>>,
}

/// What one element answered to each question of [`Bus::read_element`]. One
/// failed answer says nothing about the others.
pub struct ElementReading {
    pub state: Result<Vec<u32>, Error>,
    pub role: Result<(u32, String), Error>,
    pub attributes: Result<Attributes, Error>,
    pub name: Result<String, Error>,
    pub interfaces: Result<Vec<String>, Error>,
    pub children: Result<Vec<Option<Object>>, Error>,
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

fn known_role(raw: u32, name: String) -> Result<(u32, String), Error> {
    if raw == 0 || name.is_empty() {
        return Err(Error::Unreadable);
    }
    Ok((raw, name))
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

#[derive(Debug)]
pub(crate) enum CallError {
    Method(zbus::names::OwnedErrorName),
    Unreadable,
    Timeout,
}

tokio::task_local! {
    static REPLY_BUDGET: std::time::Duration;
}

/// Apply a timeout to each D-Bus reply in this read, including batched calls.
/// The caller still supplies a deadline for the complete operation.
pub async fn with_reply_budget<T>(budget: std::time::Duration, read: impl Future<Output = T>) -> T {
    REPLY_BUDGET.scope(budget, read).await
}

pub(crate) async fn guarded_call<B, R>(
    connection: &Connection,
    destination: &str,
    path: &str,
    interface: &str,
    method: &str,
    body: &B,
) -> Result<R, CallError>
where
    B: Serialize + DynamicType,
    R: for<'d> zbus::wire::DynamicDeserialize<'d>,
{
    call_destination(destination).map_err(|_| CallError::Unreadable)?;
    let response = connection.call_method(Some(destination), path, Some(interface), method, body);
    let result = if let Ok(budget) = REPLY_BUDGET.try_with(|budget| *budget) {
        tokio::time::timeout(budget, response)
            .await
            .map_err(|_| CallError::Timeout)?
    } else {
        response.await
    };
    let (reply, error) = match result {
        Ok(reply) => (reply, None),
        Err(zbus::Error::MethodError(name, _, reply)) => (reply, Some(name)),
        // zbus converts standard freedesktop.org D-Bus errors (including
        // UnknownObject) to a headerless variant. They cannot establish
        // staleness or owner loss.
        Err(_) => return Err(CallError::Unreadable),
    };
    reply_sender(
        destination,
        reply.header().sender().map(|name| name.as_str()),
    )
    .map_err(|_| CallError::Unreadable)?;
    if let Some(name) = error {
        return Err(CallError::Method(name));
    }
    reply
        .body()
        .deserialize()
        .map_err(|_| CallError::Unreadable)
}

pub(crate) async fn unique_owner(connection: &Connection, name: &str) -> Result<String, CallError> {
    let owner: String = guarded_call(
        connection,
        DBUS,
        "/org/freedesktop/DBus",
        DBUS,
        "GetNameOwner",
        &(name,),
    )
    .await?;
    if !is_unique_name(&owner) {
        return Err(CallError::Unreadable);
    }
    Ok(owner)
}

impl From<CallError> for Error {
    fn from(error: CallError) -> Self {
        match error {
            CallError::Timeout => Self::Timeout,
            CallError::Method(name)
                if matches!(
                    name.as_str(),
                    "org.freedesktop.DBus.Error.NameHasNoOwner"
                        | "org.freedesktop.DBus.Error.ServiceUnknown"
                        | "org.freedesktop.DBus.Error.UnknownObject"
                ) =>
            {
                Self::Stale
            }
            _ => Self::Unreadable,
        }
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
pub struct Bus(Connection, DaemonPeer, Arc<SocketPeerProcess>);

#[derive(Debug, PartialEq, Eq)]
pub struct DaemonImage {
    pub executable: VerifiedApp,
    pub deleted_library: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaemonPeer {
    pub pid: u32,
    pub uid: u32,
    pub generation: String,
}

impl Bus {
    pub async fn identify(address: &str) -> Result<AccessibilityBus, Error> {
        let bus = desk_step!(
            "Bus::identify",
            "open AT-SPI bus and bind socket peer",
            Self::open(address).await
        )?;
        let id: String = desk_step!(
            "Bus::identify",
            "D-Bus GetId",
            bus.daemon("GetId", &()).await
        )?;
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
        let bus = desk_step!(
            "Bus::connect",
            "open AT-SPI bus and bind socket peer",
            Self::open(&selected.address).await
        )?;
        if bus.1 != selected.daemon {
            return desk_step!(
                "Bus::connect",
                "compare selected and connected daemon peer",
                Err(Error::Stale)
            );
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
        let stream = desk_step!(
            "Bus::open",
            "connect AT-SPI Unix socket",
            UnixStream::connect_addr(&socket.into())
                .await
                .map_err(|_| Error::Unreadable)
        )?;
        // SO_PEERCRED must describe the stream that will carry GetConnectionCredentials.
        let credentials = stream.peer_cred().map_err(|_| Error::Unreadable)?;
        let pid = credentials
            .pid()
            .and_then(|pid| u32::try_from(pid).ok())
            .filter(|pid| *pid != 0)
            .ok_or(Error::Unreadable)?;
        let daemon = desk_step!(
            "Bus::open",
            "hold AT-SPI daemon process",
            SocketPeerProcess::open(stream.as_fd(), pid).map_err(|_| Error::Unreadable)
        )?;
        let peer = DaemonPeer {
            pid,
            uid: credentials.uid(),
            generation: desk_step!(
                "Bus::open",
                "read AT-SPI daemon generation",
                daemon
                    .read(ProcessDirectory::image_generation)
                    .map_err(|_| Error::Unreadable)
            )?,
        };
        // zbus bootstraps with its own Hello to the reserved daemon, without
        // checking the reply's sender or serial. GetId is checked separately.
        let connection = desk_step!(
            "Bus::open",
            "D-Bus authentication and Hello",
            Builder::unix_stream(stream.into_std().map_err(|_| Error::Unreadable)?)
                .build()
                .await
                .map_err(|_| Error::Unreadable)
        )?;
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

    pub fn read_local_pid_namespace(&self) -> io::Result<PidNamespace> {
        self.2.procfs.read_pid_namespace()
    }

    pub fn read_procfs_thread_group_ids(&self) -> io::Result<Vec<u32>> {
        self.2.procfs.read_thread_group_ids()
    }

    pub fn read_daemon_image(&self, identity: &IdentityReader) -> Result<DaemonImage, Refusal> {
        self.2
            .read(|proc| identity.read_daemon_image(proc))
            .map(|(executable, deleted_library)| DaemonImage {
                executable,
                deleted_library,
            })
    }

    pub fn read_app_identity(
        &self,
        pid: u32,
        identity: &IdentityReader,
    ) -> Result<VerifiedApp, Refusal> {
        identity.prove_in(&self.2.procfs.open_process(pid)?)
    }

    pub fn read_bound_app_identity(
        &self,
        pid: u32,
        identity: &IdentityReader,
        generation: &str,
        subject: &str,
    ) -> Result<VerifiedApp, Refusal> {
        identity.reprove_in(&self.2.procfs.open_process(pid)?, generation, subject)
    }

    pub async fn check_id(&self, expected: &str) -> Result<(), Error> {
        let id: String = desk_step!(
            "Bus::check_id",
            "D-Bus GetId",
            self.daemon("GetId", &()).await
        )?;
        if id == expected {
            Ok(())
        } else {
            desk_step!(
                "Bus::check_id",
                "compare selected and connected bus ID",
                Err(Error::Stale)
            )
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
        guarded_call(&self.0, destination, path, interface, method, body)
            .await
            .map_err(Error::from)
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
            peer: unique_owner(&self.0, REGISTRY).await?,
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
        #[cfg(feature = "atspi-test-support")]
        if fixture::credentials_fail(self.1.pid, &object.peer) {
            return Err(Error::Unreadable);
        }
        let mut credentials: HashMap<String, OwnedVariant> = match self
            .daemon("GetConnectionCredentials", &(&object.peer,))
            .await
        {
            Ok(credentials) => credentials,
            Err(Error::Timeout) => return Err(Error::Timeout),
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

    /// Read the daemon's Unix PID without requesting its full credential record.
    pub async fn unix_pid(&self, object: &Object) -> Result<u32, Error> {
        if !object.is_unique() {
            return Err(Error::Unreadable);
        }
        self.daemon("GetConnectionUnixProcessID", &(&object.peer,))
            .await
    }

    pub async fn children(&self, object: &Object) -> Result<Vec<Option<Object>>, Error> {
        let children: Vec<WireObject> = desk_step!(
            "AT-SPI",
            "Accessible.GetChildren",
            self.object(object, ACCESSIBLE, "GetChildren", &()).await
        )?;
        Ok(children
            .into_iter()
            .map(|child| Object::from_wire(child, &object.peer))
            .collect())
    }

    pub async fn parent(&self, object: &Object) -> Result<Option<Object>, Error> {
        let value: OwnedVariant = desk_step!(
            "AT-SPI",
            "Properties.Get(Accessible.Parent)",
            self.property(object, ACCESSIBLE, "Parent").await
        )?;
        let value = WireObject::try_from(value).map_err(|_| Error::Unreadable)?;
        Ok(Object::from_wire(value, &object.peer))
    }

    pub async fn name(&self, object: &Object) -> Result<String, Error> {
        self.property(object, ACCESSIBLE, "Name").await
    }

    pub async fn toolkit_name(&self, root: &Object) -> Result<String, Error> {
        self.property(root, "org.a11y.atspi.Application", "ToolkitName")
            .await
    }

    pub async fn role(&self, object: &Object) -> Result<(u32, String), Error> {
        let raw = self.role_number(object).await?;
        let name = self.role_name(object).await?;
        known_role(raw, name)
    }

    async fn role_number(&self, object: &Object) -> Result<u32, Error> {
        desk_step!(
            "AT-SPI",
            "Accessible.GetRole",
            self.object(object, ACCESSIBLE, "GetRole", &()).await
        )
    }

    async fn role_name(&self, object: &Object) -> Result<String, Error> {
        desk_step!(
            "AT-SPI",
            "Accessible.GetRoleName",
            self.object(object, ACCESSIBLE, "GetRoleName", &()).await
        )
    }

    pub async fn attributes(&self, object: &Object) -> Result<Attributes, Error> {
        desk_step!(
            "AT-SPI",
            "Accessible.GetAttributes",
            self.object(object, ACCESSIBLE, "GetAttributes", &()).await
        )
    }

    pub async fn state(&self, object: &Object) -> Result<Vec<u32>, Error> {
        desk_step!(
            "AT-SPI",
            "Accessible.GetState",
            self.object(object, ACCESSIBLE, "GetState", &()).await
        )
    }

    /// Ask one element everything that doesn't depend on another answer, all at
    /// once. The field's text isn't among it: that may be asked only after the
    /// element and its ancestors were found not to hold a secret. The calls
    /// stay in this future, so the caller's deadline ends all of them.
    pub async fn read_element(&self, object: &Object) -> ElementReading {
        let (state, role_number, role_name, attributes, name, interfaces, children) = tokio::join!(
            self.state(object),
            self.role_number(object),
            self.role_name(object),
            self.attributes(object),
            self.name(object),
            self.interfaces(object),
            self.children(object),
        );
        ElementReading {
            state,
            role: role_number.and_then(|raw| known_role(raw, role_name?)),
            attributes,
            name,
            interfaces,
            children,
        }
    }

    /// Return raw state and child references in input order. Keep the calls in
    /// this future so dropping it at the caller's deadline stops the batch.
    pub async fn read_tree_batch(
        &self,
        objects: &[&Object],
    ) -> Result<Vec<TreeNodeReading>, Error> {
        if objects.len() > MAX_TREE_BATCH_NODES {
            return Err(Error::Unreadable);
        }
        let mut batch: Vec<_> = objects
            .iter()
            .map(|&object| {
                let call = Box::pin(async move {
                    let (state, children) =
                        tokio::try_join!(self.state(object), self.children(object))?;
                    Ok::<_, Error>(TreeNodeReading { state, children })
                });
                (Some(call), None)
            })
            .collect();
        poll_fn(|cx| {
            let mut waiting = false;
            for (call, reply) in &mut batch {
                if let Some(pending) = call {
                    match pending.as_mut().poll(cx) {
                        Poll::Pending => waiting = true,
                        Poll::Ready(result) => {
                            *reply = Some(result?);
                            *call = None;
                        }
                    }
                }
            }
            if waiting {
                Poll::Pending
            } else {
                Poll::Ready(
                    batch
                        .iter_mut()
                        .map(|(_, reply)| reply.take().ok_or(Error::Unreadable))
                        .collect(),
                )
            }
        })
        .await
    }

    /// Ask for up to two matches so callers can distinguish sole focus from ambiguity.
    pub async fn focused_matches(&self, root: &Object) -> Result<Vec<Option<Object>>, Error> {
        const MATCH_ALL: i32 = 1;
        const SORT_CANONICAL: u32 = 1;
        // The masks are AT-SPI state and role bitsets; empty MATCH_ALL masks
        // and lists leave roles, attributes and interfaces unrestricted.
        let rule: CollectionRule = (
            vec![1 << STATE_FOCUSED, 0],
            MATCH_ALL,
            Attributes::new(),
            MATCH_ALL,
            vec![0; 4],
            MATCH_ALL,
            Vec::new(),
            MATCH_ALL,
            false,
        );
        let references: Vec<WireObject> = desk_step!(
            "AT-SPI",
            "Collection.GetMatches",
            self.object(
                root,
                COLLECTION,
                "GetMatches",
                &(rule, SORT_CANONICAL, 2_i32, true),
            )
            .await
        )?;
        Ok(references
            .into_iter()
            .map(|object| Object::from_wire(object, &root.peer))
            .collect())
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

    /// Insert `text` at a character offset and leave the rest of the field to
    /// the application. The toolkits disagree about what `length` counts, so
    /// the caller has to know which one this is.
    pub async fn insert_text(
        &self,
        object: &Object,
        position: i32,
        text: &str,
        length: i32,
    ) -> Result<bool, Error> {
        self.object(object, EDITABLE, "InsertText", &(position, text, length))
            .await
    }

    pub async fn set_text(&self, object: &Object, text: &str) -> Result<bool, Error> {
        self.object(object, EDITABLE, "SetTextContents", &(text,))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroU32;
    use zbus::Message;

    async fn message_bus() -> (Bus, reply_fixture::ReplyFixture) {
        let (connection, fixture) = reply_fixture::ReplyFixture::new().await;
        let pid = std::process::id();
        let daemon = SocketPeerProcess::bind(pid, None).unwrap();
        let peer = DaemonPeer {
            pid,
            uid: 0,
            generation: String::new(),
        };
        (Bus(connection, peer, Arc::new(daemon)), fixture)
    }

    #[tokio::test]
    async fn bus_call_reads_only_replies_with_the_requested_sender_and_serial() {
        let (bus, mut fixture) = message_bus().await;
        for sender in [Some(":1.43"), None, Some(":1.42")] {
            let read = bus.call::<_, String>(":1.42", ROOT, ACCESSIBLE, "GetRoleName", &());
            let answer = async {
                let request = fixture.request(":1.42", "GetRoleName").await;
                let header = request.header();
                let wrong_serial = NonZeroU32::MAX;
                assert_ne!(header.primary().serial_num(), wrong_serial);
                fixture.reply(
                    Message::method_return(&header)
                        .sender(":1.42")
                        .reply_serial(Some(wrong_serial))
                        .build(&"wrong serial")
                        .unwrap(),
                );
                let reply = Message::method_return(&header);
                let reply = match sender {
                    Some(name) => reply.sender(name),
                    None => reply,
                };
                fixture.reply(reply.build(&"matching serial").unwrap());
            };
            let (result, ()) = tokio::join!(read, answer);
            if sender == Some(":1.42") {
                assert_eq!(result.as_deref(), Ok("matching serial"));
            } else {
                assert_eq!(result, Err(Error::Unreadable), "sender {sender:?}");
            }
        }
    }

    #[tokio::test]
    #[cfg(feature = "atspi-test-support")]
    async fn selected_bus_id_mismatch_refuses_an_otherwise_proven_daemon() {
        let selected = fixture::TestAtspiBus::start().await;
        let unrelated = fixture::TestAtspiBus::start().await;
        assert!(Bus::connect(&selected.selected).await.is_ok());
        assert_ne!(selected.selected.id, unrelated.selected.id);
        let mut mismatched = selected.selected.clone();
        mismatched.id = unrelated.selected.id.clone();
        assert!(matches!(Bus::connect(&mismatched).await, Err(Error::Stale)));
    }

    #[tokio::test]
    async fn bus_call_never_sends_to_an_activatable_name() {
        let (bus, mut fixture) = message_bus().await;
        assert_eq!(
            bus.call::<_, String>(REGISTRY, ROOT, ACCESSIBLE, "GetRoleName", &())
                .await,
            Err(Error::Unreadable)
        );
        fixture.assert_no_request();
    }

    #[tokio::test]
    async fn bus_call_treats_headerless_fdo_errors_as_unreadable() {
        let (bus, mut fixture) = message_bus().await;
        let read = bus.call::<_, String>(":1.42", ROOT, ACCESSIBLE, "GetRoleName", &());
        let answer = async {
            let request = fixture.request(":1.42", "GetRoleName").await;
            fixture.reply(
                Message::error(
                    &request.header(),
                    "org.freedesktop.DBus.Error.UnknownObject",
                )
                .sender(":1.42")
                .build(&"not found")
                .unwrap(),
            );
        };
        assert_eq!(tokio::join!(read, answer).0, Err(Error::Unreadable));
    }

    #[tokio::test]
    async fn one_elements_questions_are_all_in_flight_before_the_first_answer() {
        let (bus, mut fixture) = message_bus().await;
        let object = Object {
            peer: ":1.42".into(),
            path: "/fixture/entry".into(),
        };
        let answer = async {
            // Nothing is answered until every question has arrived.
            let mut requests = Vec::new();
            for _ in 0..7 {
                requests.push(fixture.next_request().await);
            }
            fixture.assert_no_request();
            for request in &requests {
                let header = request.header();
                assert_eq!(header.destination().unwrap().as_str(), object.peer);
                let reply = Message::method_return(&header).sender(":1.42");
                let reply = match header.member().unwrap().as_str() {
                    "GetState" => reply.build(&vec![1_u32 << STATE_FOCUSED, 0]),
                    "GetRole" => reply.build(&79_u32),
                    "GetRoleName" => reply.build(&"entry"),
                    // One refusal must not cost the other answers.
                    "GetAttributes" => Message::error(&header, "org.example.Refused")
                        .sender(":1.42")
                        .build(&"no attributes"),
                    "Get" => reply.build(&zbus::Variant::from("Message")),
                    "GetInterfaces" => reply.build(&vec![TEXT, EDITABLE]),
                    "GetChildren" => reply.build(&Vec::<WireObject>::new()),
                    other => panic!("unexpected question {other}"),
                };
                fixture.reply(reply.unwrap());
            }
        };
        let (reading, ()) = tokio::join!(bus.read_element(&object), answer);
        assert_eq!(reading.state, Ok(vec![1 << STATE_FOCUSED, 0]));
        assert_eq!(reading.role, Ok((79, "entry".into())));
        assert_eq!(reading.attributes, Err(Error::Unreadable));
        assert_eq!(reading.name, Ok("Message".into()));
        assert_eq!(
            reading.interfaces,
            Ok(vec![TEXT.to_owned(), EDITABLE.to_owned()])
        );
        assert_eq!(reading.children, Ok(Vec::new()));
    }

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
        let process = SocketPeerProcess::bind(pid, None).unwrap();
        assert_eq!(
            process.read(ProcessDirectory::image_generation).unwrap(),
            crate::identity::process_image_generation(pid).unwrap()
        );
    }

    #[cfg(feature = "atspi-test-support")]
    #[tokio::test]
    #[ignore = "ci: requires a native Linux kernel with SO_PEERPIDFD and dbus-daemon"]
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
            bus.read_local_pid_namespace().unwrap()
        );
        assert_eq!(
            bus.read_procfs_thread_group_ids().unwrap(),
            [std::process::id()]
        );

        let other_pid = std::process::id();
        let other = PidFd::open_process(other_pid).unwrap();
        assert_eq!(
            SocketPeerProcess::bind(pid, Some(other)).unwrap_err(),
            Refusal::StaleReference
        );
        let during_read = bus.2.read(|_| {
            drop(fixture);
            Ok(())
        });
        assert_eq!(during_read, Err(Refusal::StaleReference));
        assert_eq!(bus.2.check_live(), Err(Refusal::StaleReference));
        assert_eq!(
            bus.2.read(|_| panic!("read after peer exit")),
            Err::<(), _>(Refusal::StaleReference)
        );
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
