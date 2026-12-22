//! Epoch-bound AT-SPI application and element identities.
//!
//! Registry peers on the selected bus that prove the same PID and process generation form one app's window set.
//! Every connection in a same-process union belongs to one proven process; a connection can still mis-describe its own windows, as a single connection can.
//! A peer on a different accessibility bus is not present in the selected bus's registry and cannot join the union.
//! A registry entry whose connection credentials and daemon PID lookup both fail is not attributed to any app; it cannot be read or targeted, and it does not block other apps.

use std::collections::HashSet;
use std::future::Future;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cerebellum_linux::atspi::{self, Attributes, Bus, Error, Object};
use cerebellum_linux::identity::{self, VerifiedApp};
use serde::{Deserialize, Serialize};

use super::{DriverError, ProcessGrant};
use crate::app_state::source::{ElementHandle, ElementToken, RawAppState, RawElement, ReadBounds};

macro_rules! desk_step {
    ($function:expr, $request:expr, $result:expr) => {{
        #[cfg(feature = "desk-probe")]
        let result = cerebellum_linux::desk_step!($function, $request, $result);
        #[cfg(not(feature = "desk-probe"))]
        let result = $result;
        result
    }};
}

mod actions;
pub use actions::{ClassifiedFocus, KeyboardFocus};
pub mod input;
pub mod launch;
pub mod picture;
pub mod pointer;
mod scoped;
mod tree;

#[derive(Clone)]
pub struct Live {
    pub epoch: u64,
    pub bus: Bus,
}

/// The session selects the current bus and verifies the process generation and
/// executable. An accessibility peer's UI reports cannot prove its identity.
pub trait Session: Send + Sync {
    fn current(&self) -> Result<Live, &'static str>;
    fn frontmost_pid(&self) -> Option<u32> {
        None
    }
    fn x11_has_no_active_window(&self) -> bool {
        false
    }
    fn hardware_input(&self) -> Result<(Instant, Option<Instant>), &'static str> {
        Err("observer_unavailable")
    }
    fn prove(&self, bus: &Bus, pid: u32) -> Result<VerifiedApp, identity::Refusal>;
    fn reprove(
        &self,
        bus: &Bus,
        pid: u32,
        generation: &str,
        subject: &str,
    ) -> Result<VerifiedApp, identity::Refusal>;

    #[cfg(feature = "test-support")]
    fn record_write_setter_ack_for_test(&self, _elapsed: Duration) {}
}

#[derive(Clone)]
pub struct Source(pub Arc<dyn Session>);

#[derive(Deserialize, Serialize)]
struct Binding {
    epoch: u64,
    peer: String,
    generation: String,
}

impl Binding {
    fn decode(evidence: &str) -> Result<Self, &'static str> {
        evidence
            .strip_prefix("atspi:")
            .and_then(|body| serde_json::from_str(body).ok())
            .ok_or("stale_reference")
    }

    fn root(&self) -> Object {
        Object {
            peer: self.peer.clone(),
            path: atspi::ROOT.to_owned(),
        }
    }
}

pub fn kernel_generation(evidence: &str) -> String {
    Binding::decode(evidence).map_or_else(|_| evidence.to_owned(), |binding| binding.generation)
}

#[derive(Debug, Clone)]
struct Token {
    object: Object,
    grant: ProcessGrant,
    raw_role: Option<(u32, String)>,
    attributes: Option<Attributes>,
}

impl ElementToken for Token {
    fn same_element(&self, other: &dyn ElementToken) -> bool {
        other
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|other| self.grant == other.grant && self.object == other.object)
    }

    fn identity_hash(&self) -> u64 {
        let mut hash = DefaultHasher::new();
        self.grant.pid.hash(&mut hash);
        self.grant.bundle_identity.hash(&mut hash);
        self.grant.process_generation_evidence.hash(&mut hash);
        self.object.hash(&mut hash);
        hash.finish()
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

const QUERY_LIMIT: Duration = Duration::from_millis(500);
const STALE: &str = "stale_reference";
const UNREADABLE: &str = "accessibility_tree_unavailable";

fn reason(error: Error) -> &'static str {
    match error {
        Error::Stale => STALE,
        Error::Unreadable | Error::Timeout => UNREADABLE,
    }
}

#[derive(Debug)]
pub struct Application {
    pub name: String,
    pub pid: u32,
    pub proof: Result<VerifiedApp, identity::Refusal>,
    pub grant: Option<ProcessGrant>,
}

struct Open {
    live: Live,
    root: Object,
    roots: Vec<Object>,
    app: VerifiedApp,
}

impl Open {
    fn select_peer(&mut self, peer: &str) -> Result<(), &'static str> {
        self.root = self
            .roots
            .iter()
            .find(|root| root.peer == peer)
            .ok_or(STALE)?
            .clone();
        Ok(())
    }

    async fn match_process_peers(&self, pid: u32) -> Result<(), Error> {
        let current = process_peers(&self.live.bus, &self.root, pid).await?;
        if current.len() != self.roots.len()
            || current.iter().any(|root| !self.roots.contains(root))
        {
            return desk_step!(
                "AT-SPI app peers",
                "require unchanged same-process peer set",
                Err(Error::Stale)
            );
        }
        Ok(())
    }
}

async fn process_peers(bus: &Bus, anchor: &Object, pid: u32) -> Result<Vec<Object>, Error> {
    let registry = desk_step!(
        "AT-SPI app peers",
        "read registry",
        bus.applications().await
    )?;
    if !registry.contains(anchor) {
        return desk_step!(
            "AT-SPI app peers",
            "require bound peer in registry",
            Err(Error::Stale)
        );
    }
    let mut seen = HashSet::from([anchor.clone()]);
    let mut peers = vec![anchor.clone()];
    for root in registry {
        if !seen.insert(root.clone()) {
            continue;
        }
        match bus.pid(&root).await {
            Ok(actual) if actual == pid => {
                #[cfg(feature = "desk-probe")]
                atspi_peer_note("admit peer with matching daemon credentials", &root);
                peers.push(root);
            }
            Err(Error::Timeout) => return Err(Error::Timeout),
            Err(_) => {
                // A Unix PID alone can rule out a peer, but cannot admit it.
                // Without either reading there is no proof it is unrelated.
                let unix_pid = bus.unix_pid(&root).await;
                if unix_pid == Err(Error::Timeout) {
                    return Err(Error::Timeout);
                }
                if !matches!(unix_pid, Ok(other) if other != 0 && other != pid) {
                    #[cfg(feature = "desk-probe")]
                    atspi_peer_note("refuse peer without proof it is unrelated", &root);
                    return Err(Error::Unreadable);
                }
            }
            Ok(_) => (),
        }
    }
    Ok(peers)
}

#[cfg(feature = "desk-probe")]
fn atspi_peer_note(decision: &'static str, root: &Object) {
    cerebellum_linux::desk_trace::note(
        "AT-SPI app peers",
        decision,
        format_args!("peer={}", root.peer),
    );
}

impl Source {
    pub fn inventory(&self) -> Result<Vec<Application>, &'static str> {
        let live = self.0.current()?;
        let entries = atspi::bounded(Instant::now() + ReadBounds::default().timeout, async {
            let mut entries = Vec::new();
            let mut seen = HashSet::new();
            for root in live.bus.applications().await? {
                if !seen.insert(root.clone()) {
                    continue;
                }
                let Ok(pid) = live.bus.pid(&root).await else {
                    continue;
                };
                let proof = self.0.prove(&live.bus, pid);
                let name = live.bus.name(&root).await.unwrap_or_default();
                let grant = proof.as_ref().ok().map(|app| ProcessGrant {
                    pid,
                    bundle_identity: app.subject.clone(),
                    process_generation_evidence: format!(
                        "atspi:{}",
                        serde_json::to_string(&Binding {
                            epoch: live.epoch,
                            peer: root.peer,
                            generation: app.generation_evidence(),
                        })
                        .expect("binding contains only primitive values")
                    ),
                });
                let name = if name.trim().is_empty() {
                    proof
                        .as_ref()
                        .ok()
                        .and_then(|app| app.path.file_name())
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default()
                } else {
                    name
                };
                entries.push(Application {
                    name,
                    pid,
                    proof,
                    grant,
                });
            }
            Ok(entries)
        })
        .map_err(reason)?;
        self.same_epoch(live.epoch)?;
        Ok(entries)
    }

    fn same_epoch(&self, epoch: u64) -> Result<(), &'static str> {
        if self.0.current()?.epoch != epoch {
            return Err(STALE);
        }
        Ok(())
    }

    fn open(&self, grant: &ProcessGrant, deadline: Instant) -> Result<Open, &'static str> {
        let binding = Binding::decode(&grant.process_generation_evidence)?;
        let live = self.0.current()?;
        self.open_live(grant, binding, live, deadline)
    }

    fn open_live(
        &self,
        grant: &ProcessGrant,
        binding: Binding,
        live: Live,
        deadline: Instant,
    ) -> Result<Open, &'static str> {
        if live.epoch != binding.epoch {
            return Err(STALE);
        }
        let root = binding.root();
        let actual_pid = desk_step!(
            "AT-SPI app peers",
            "prove bound peer's daemon credentials",
            atspi::bounded(deadline, live.bus.pid(&root))
        )
        .map_err(reason)?;
        if actual_pid != grant.pid {
            return Err(STALE);
        }
        let app = self
            .0
            .reprove(
                &live.bus,
                grant.pid,
                &binding.generation,
                &grant.bundle_identity,
            )
            .map_err(|e| e.reason())?;
        let roots = desk_step!(
            "AT-SPI app peers",
            "resolve same-process peer set",
            atspi::bounded(deadline, process_peers(&live.bus, &root, grant.pid))
        )
        .map_err(reason)?;
        for _peer in roots.iter().skip(1) {
            #[cfg(feature = "desk-probe")]
            atspi_peer_note("verify executable for additional peer", _peer);
            desk_step!(
                "AT-SPI app peers",
                "reprove same-process peer executable",
                self.0.reprove(
                    &live.bus,
                    grant.pid,
                    &binding.generation,
                    &grant.bundle_identity,
                )
            )
            .map_err(|error| error.reason())?;
        }
        Ok(Open {
            live,
            root,
            roots,
            app,
        })
    }

    pub fn verify(&self, grant: &ProcessGrant) -> Result<(), &'static str> {
        let open = self.open(grant, Instant::now() + QUERY_LIMIT)?;
        self.same_epoch(open.live.epoch)
    }

    /// What `describe` makes of the grant's proven program and the name it
    /// registered. The name is given as the application chose it.
    pub fn bound_display_name(
        &self,
        grant: &ProcessGrant,
        describe: impl FnOnce(&VerifiedApp, Option<&str>) -> String,
    ) -> Result<String, &'static str> {
        let deadline = Instant::now() + QUERY_LIMIT;
        let open = self.open(grant, deadline)?;
        let name = atspi::bounded(deadline, open.live.bus.name(&open.root))
            .ok()
            .filter(|name| !name.trim().is_empty());
        self.same_epoch(open.live.epoch)?;
        Ok(describe(&open.app, name.as_deref()))
    }

    pub fn token_grant(element: &ElementHandle) -> Option<&ProcessGrant> {
        element
            .as_any()
            .downcast_ref::<Token>()
            .map(|token| &token.grant)
    }

    fn resolve_token<'a>(
        &self,
        element: &'a ElementHandle,
        deadline: Instant,
    ) -> Result<(&'a Token, Open), &'static str> {
        let token = element.as_any().downcast_ref::<Token>().ok_or(STALE)?;
        let mut open = self.open(&token.grant, deadline)?;
        open.select_peer(&token.object.peer)?;
        Ok((token, open))
    }

    pub fn read_tree(
        &self,
        target: &ProcessGrant,
        element: Option<&ElementHandle>,
        bounds: ReadBounds,
    ) -> Result<RawAppState, &'static str> {
        let deadline = Instant::now() + bounds.timeout;
        let mut open = self.open(target, deadline)?;
        let object = if let Some(handle) = element {
            let token = handle.as_any().downcast_ref::<Token>().ok_or(STALE)?;
            if &token.grant != target {
                return Err(STALE);
            }
            open.select_peer(&token.object.peer)?;
            &token.object
        } else {
            &open.root
        };
        let state = atspi::bounded(
            deadline,
            tree::read(&open, target, object, element.is_some(), bounds),
        )
        .map_err(reason)?;
        self.same_epoch(open.live.epoch)?;
        Ok(state)
    }

    pub fn driver_error(reason: &'static str) -> DriverError {
        DriverError::StartupRefused(reason)
    }
}

type NodeFuture<'a> = Pin<Box<dyn Future<Output = Result<Option<RawElement>, Error>> + 'a>>;
