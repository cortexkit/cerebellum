//! Asks the CortexKit service for one planned restart of this process when the
//! person has allowed something in macOS that only a new process can use.
//!
//! We never exit by ourselves: the service would count that as a crash. We ask
//! only when no Fonso would lose anything, and at most once in the life of a
//! process. If a restart doesn't help, asking for another one would never end.
//! So a file says for which permissions we asked. An entry goes when a process
//! can use its permission, or when macOS says that it is off.

use std::{
    io,
    path::PathBuf,
    sync::{atomic::Ordering, Arc, Mutex, MutexGuard, OnceLock, PoisonError},
};

use serde::{Deserialize, Serialize};
use subc_protocol::Frame;

use super::{daemon::DaemonBackend, Backend as _, Error, Permission};
use crate::Planes;

/// Shown when we can't promise that the restart comes by itself.
pub(crate) const HAS_TO_RESTART: &str =
    "You have already allowed this. Browser and Computer Use has to \
    restart before it can use it. Tell the person and don't repeat the action until it restarts.";
const RESTARTS_NOW: &str = "You have already allowed this. Browser and Computer Use restarts now. \
    Try again in ten seconds.";
const RESTARTS_LATER: &str = "You have already allowed this. Browser and Computer Use takes it up \
    when it restarts. It restarts by itself as soon as no Fonso uses a browser or an app.";
const STILL_UNUSABLE: &str = "macOS allows this, but Browser and Computer Use still can't use it. \
    Switch it off and on again in System Settings. If that doesn't help, restart the Mac.";

/// The service gives this reason a limit of its own.
pub(super) const REASON: &str = "os_permission_granted";
/// The service can't tell yet which launch this process belongs to. It may in a moment.
const BUSY: &str = "busy";

/// A folder of its own, because the backup leaves it out: on another computer
/// the file would say that we asked for something there.
const FOLDER: &str = "permission-restart";
const FILE: &str = "asked.json";

/// What is known about a permission of this process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Seen {
    /// This process can use it.
    Usable,
    /// A fresh copy of the program could use it, but this process can't.
    Pending,
    /// A fresh copy can't use it either.
    Off,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Document {
    version: u64,
    asked_for: Vec<Entry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    /// Text, so that a permission that only another version knows stays.
    permission: String,
    /// The version that asked. Only for a person who reads the file.
    module_version: String,
}

impl Default for Document {
    fn default() -> Self {
        Self {
            version: super::RESTART_FORMAT.version,
            asked_for: Vec::new(),
        }
    }
}

impl Document {
    fn names(&self, permission: Permission) -> bool {
        self.asked_for
            .iter()
            .any(|entry| entry.permission == permission.name())
    }

    fn with(mut self, permissions: &[Permission]) -> Self {
        for permission in permissions {
            if !self.names(*permission) {
                self.asked_for.push(Entry {
                    permission: permission.name().into(),
                    module_version: env!("CARGO_PKG_VERSION").into(),
                });
            }
        }
        self
    }

    fn without(mut self, permissions: &[Permission]) -> Self {
        self.asked_for
            .retain(|entry| permissions.iter().all(|p| p.name() != entry.permission));
        self
    }
}

enum Storage {
    /// For planes that aren't the person's.
    Memory,
    File(PathBuf),
    /// This process has no data home, so nothing can be remembered.
    Unavailable,
}

impl Storage {
    /// It raises no format floor: a version that doesn't know the file can do
    /// without it.
    fn load(&self) -> io::Result<Document> {
        let path = match self {
            Self::Memory => return Ok(Document::default()),
            Self::Unavailable => return Err(io::ErrorKind::NotFound.into()),
            Self::File(path) => path,
        };
        let bytes = match crate::permission_files::read(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Document::default()),
            bytes => bytes?,
        };
        let document: Document = serde_json::from_slice(&bytes)?;
        super::RESTART_FORMAT
            .refuse_newer(document.version)
            .map_err(io::Error::other)?;
        Ok(document)
    }

    fn save(&self, document: &Document) -> io::Result<()> {
        match self {
            Self::Memory => Ok(()),
            Self::Unavailable => Err(io::ErrorKind::NotFound.into()),
            Self::File(path) => {
                crate::permission_files::check(path)?;
                crate::private_content::write_atomically(path, &serde_json::to_vec(document)?)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Step {
    #[default]
    Unasked,
    /// The service was busy, so we may ask once more.
    AskedWhileBusy,
    /// Whatever the answer was, this process doesn't ask again.
    Asked,
}

struct State {
    /// As the file holds it. `None` when it couldn't be read: then nobody knows
    /// for what we asked before, and we don't ask.
    document: Option<Document>,
    /// The entries that this process wrote. The others come from an earlier one,
    /// so the restart they asked for is over.
    ours: Vec<Permission>,
    /// What we want to restart for.
    wanted: Vec<Permission>,
    step: Step,
    /// Whether a task waits for the moment to ask.
    waiting: bool,
}

pub(crate) struct PlannedRestart {
    /// Only set when the service offers the request and started this process.
    service: OnceLock<Arc<DaemonBackend>>,
    storage: Storage,
    state: Mutex<State>,
}

impl Default for PlannedRestart {
    fn default() -> Self {
        Self::new(Storage::Memory)
    }
}

impl PlannedRestart {
    fn new(storage: Storage) -> Self {
        let document = storage.load().ok();
        Self {
            service: OnceLock::new(),
            storage,
            state: Mutex::new(State {
                document,
                ours: Vec::new(),
                wanted: Vec::new(),
                step: Step::default(),
                waiting: false,
            }),
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn production() -> Self {
        Self::new(match cerebellum_core::platform_dirs::data_home() {
            Some(home) => Storage::File(
                cerebellum_core::format_floor::module_directory(&home)
                    .join(FOLDER)
                    .join(FILE),
            ),
            None => Storage::Unavailable,
        })
    }

    pub(super) fn connect(&self, service: Arc<DaemonBackend>) {
        let _ = self.service.set(service);
    }

    pub(super) fn deliver(&self, frame: &Frame) -> bool {
        self.service
            .get()
            .is_some_and(|service| service.deliver(frame))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // Each change is complete before the next one can panic.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The permissions for which the file has an entry.
    #[cfg(target_os = "macos")]
    pub(crate) fn remembered(&self) -> Vec<Permission> {
        let state = self.state();
        let named = |permission: &Permission| {
            let document = state.document.as_ref();
            document.is_some_and(|document| document.names(*permission))
        };
        super::Feature::ComputerUse
            .permissions()
            .iter()
            .copied()
            .filter(named)
            .collect()
    }

    /// Take note of what was seen in a call of a Fonso or of the settings page. If
    /// a permission only needs a restart, plan it and return what to say. The
    /// request itself goes out after that call's reply.
    pub(crate) async fn saw(
        self: &Arc<Self>,
        planes: &Planes,
        seen: &[(Permission, Seen)],
    ) -> Option<&'static str> {
        let (pending, over): (Vec<_>, Vec<_>) =
            seen.iter().partition(|(_, seen)| *seen == Seen::Pending);
        let names = |seen: Vec<(Permission, Seen)>| -> Vec<_> {
            seen.into_iter().map(|(permission, _)| permission).collect()
        };
        let (mut pending, over) = (names(pending), names(over));
        self.forget(over).await;
        if pending.is_empty() {
            return None;
        }
        let first = {
            let mut state = self.state();
            let Some(document) = &state.document else {
                return Some(HAS_TO_RESTART);
            };
            pending.retain(|p| !document.names(*p) || state.ours.contains(p));
            if pending.is_empty() {
                return Some(STILL_UNUSABLE);
            }
            if self.service.get().is_none()
                || planes.draining.load(Ordering::Acquire)
                || state.step == Step::Asked
            {
                return Some(HAS_TO_RESTART);
            }
            for permission in pending {
                if !state.wanted.contains(&permission) {
                    state.wanted.push(permission);
                }
            }
            state.step == Step::Unasked
        };
        let must_wait = planes.work_is_open(1);
        // Written before the reply, because we can't promise a restart otherwise.
        if !must_wait && !self.remember().await {
            self.state().wanted.clear();
            return Some(HAS_TO_RESTART);
        }
        self.ask_when_nothing_is_open(planes);
        Some(match (first, must_wait) {
            (false, _) => HAS_TO_RESTART,
            (true, true) => RESTARTS_LATER,
            (true, false) => RESTARTS_NOW,
        })
    }

    fn ask_when_nothing_is_open(self: &Arc<Self>, planes: &Planes) {
        if std::mem::replace(&mut self.state().waiting, true) {
            return;
        }
        let (restart, planes) = (Arc::clone(self), planes.clone());
        tokio::spawn(async move {
            let mut drain = planes.drain_signal.subscribe();
            loop {
                let work_ends = planes.work_ends();
                // A new process comes anyway.
                if *drain.borrow_and_update() {
                    return;
                }
                if !planes.work_is_open(0) {
                    break;
                }
                tokio::select! {
                    () = work_ends => {}
                    changed = drain.changed() => if changed.is_err() { return },
                }
            }
            // A call that comes during the request may plan the next one.
            restart.state().waiting = false;
            restart.ask().await;
        });
    }

    async fn ask(self: &Arc<Self>) {
        // Everything may have been switched off again while we waited.
        if self.state().wanted.is_empty() || !self.remember().await {
            return;
        }
        let Some(service) = self.service.get() else {
            return;
        };
        let step = std::mem::replace(&mut self.state().step, Step::Asked);
        if step == Step::Asked {
            return;
        }
        let refused = match service.restart_self().await {
            Ok(()) => return,
            // It may have taken the request.
            Err(Error::OutcomeUnknown | Error::Protocol) => return,
            Err(Error::Refused { code }) => code,
            Err(Error::Unsupported | Error::InvalidParams | Error::NotSent) => String::new(),
        };
        if refused == BUSY && step == Step::Unasked {
            self.state().step = Step::AskedWhileBusy;
        }
        // No restart comes from this. An entry would say that one didn't help.
        let ours = self.state().ours.clone();
        self.forget(ours).await;
    }

    /// Write an entry for everything that is wanted. Whether the file has them now.
    async fn remember(self: &Arc<Self>) -> bool {
        self.change(|state| {
            let wanted = state.wanted.clone();
            let document = state.document.clone()?;
            let new = wanted.into_iter().filter(|p| !document.names(*p));
            state.ours.extend(new);
            Some(document.with(&state.wanted))
        })
        .await
    }

    async fn forget(self: &Arc<Self>, permissions: Vec<Permission>) {
        let known = {
            let state = self.state();
            let document = state.document.as_ref();
            permissions.iter().any(|p| {
                state.wanted.contains(p) || document.is_some_and(|document| document.names(*p))
            })
        };
        if known {
            // An entry that can't be taken out stays, and we don't ask for it.
            self.change(move |state| {
                state.wanted.retain(|p| !permissions.contains(p));
                state.ours.retain(|p| !permissions.contains(p));
                Some(state.document.clone()?.without(&permissions))
            })
            .await;
        }
    }

    /// Replace the document in the file and here, or neither. The file is written
    /// with the state locked, so that two changes can't overtake each other.
    async fn change(
        self: &Arc<Self>,
        next: impl FnOnce(&mut State) -> Option<Document> + Send + 'static,
    ) -> bool {
        let restart = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let mut state = restart.state();
            let ours = state.ours.clone();
            let Some(document) = next(&mut state) else {
                return false;
            };
            if state.document.as_ref() != Some(&document) {
                if restart.storage.save(&document).is_err() {
                    state.ours = ours;
                    return false;
                }
                state.document = Some(document);
            }
            true
        })
        .await
        .unwrap_or(false)
    }
}

#[cfg(test)]
pub(crate) mod tests;
