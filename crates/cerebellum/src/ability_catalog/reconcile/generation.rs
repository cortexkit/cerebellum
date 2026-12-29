use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer};
use serde_json::Value;

use super::{
    super::verify::Pin,
    records::{AppliedSnapshot, InstalledPackage},
};

#[derive(Deserialize)]
pub(super) struct GenerationRead {
    #[serde(rename = "generation")]
    pub(super) revision: u64,
    pub(super) active: Option<Generation>,
    ready: Vec<Generation>,
    locked: Vec<Locked>,
    pub(super) pending_error: Option<ErrorCode>,
}

#[derive(Deserialize)]
struct Locked {
    name: String,
    incarnation: String,
}

#[derive(Deserialize)]
pub(super) struct ErrorCode {
    pub(super) code: String,
}

#[derive(Deserialize)]
pub(super) struct Generation {
    #[serde(rename = "generation_id")]
    pub(super) id: String,
    state: State,
    closure: Vec<Value>,
    #[serde(default, deserialize_with = "recorded_consumers")]
    pub(super) consumers: Option<Vec<String>>,
    error: Option<PinError>,
    #[serde(default)]
    pinned_status: Vec<PinStatus>,
    #[serde(skip)]
    pub(super) abilities: BTreeMap<String, AbilityPin>,
}

fn recorded_consumers<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<String>>, D::Error> {
    Vec::deserialize(deserializer).map(Some)
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum State {
    Ready,
    Active,
    Degraded,
}

#[derive(Deserialize)]
struct PinError {
    code: String,
    name: Option<String>,
    version: Option<String>,
}

#[derive(Deserialize)]
struct PinStatus {
    name: String,
    version: String,
    state: String,
    stale_since_ms: Option<u64>,
}

#[derive(Deserialize)]
pub(super) struct AbilityPin {
    pub(super) incarnation: String,
    #[serde(flatten)]
    pub(super) pin: Pin,
}

impl GenerationRead {
    pub(super) fn parse(reply: Value) -> Option<Self> {
        // The catalog sends `active: null` when nothing is installed. Serde
        // also accepts a missing Option or a positional array. Neither is
        // evidence that an installation (and its saved permissions) is gone.
        reply.get("active")?;
        let mut read: Self = serde_json::from_value(reply).ok()?;
        if read.ready.len() > 1
            || read
                .locked
                .iter()
                .any(|entry| entry.name.is_empty() || entry.incarnation.is_empty())
        {
            return None;
        }
        let names = read
            .locked
            .iter()
            .map(|entry| &entry.name)
            .collect::<std::collections::BTreeSet<_>>();
        if names.len() != read.locked.len() {
            return None;
        }
        if let Some(ready) = read.ready.first_mut() {
            if ready.state != State::Ready {
                return None;
            }
            ready.parse_closure()?;
        }
        if let Some(active) = &mut read.active {
            if active.state == State::Ready {
                return None;
            }
            active.parse_closure()?;
        }
        Some(read)
    }

    pub(super) fn ready(&self) -> Option<&Generation> {
        self.ready.first()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.active.is_none() && self.ready.is_empty() && self.locked.is_empty()
    }

    pub(super) fn contains_generation(&self, id: &str) -> bool {
        self.active
            .iter()
            .chain(&self.ready)
            .any(|generation| generation.id == id)
    }

    pub(super) fn mark_unlocked(&self, snapshot: &mut AppliedSnapshot) {
        let locked = self.locked_incarnations();
        for (name, entry) in &mut snapshot.packages {
            entry.unlocked = locked.get(name) != Some(&entry.incarnation);
        }
    }

    pub(super) fn retain_locked(
        &self,
        snapshot: &mut AppliedSnapshot,
        deferred: &BTreeMap<String, InstalledPackage>,
    ) {
        let locked: BTreeMap<_, _> = self
            .locked
            .iter()
            .map(|entry| (entry.name.as_str(), entry.incarnation.as_str()))
            .collect();
        snapshot.packages.retain(|name, entry| {
            deferred.contains_key(name)
                || locked.get(name.as_str()).copied() == Some(entry.incarnation.as_str())
        });
    }

    pub(super) fn locked_incarnations(&self) -> BTreeMap<String, String> {
        self.locked
            .iter()
            .map(|entry| (entry.name.clone(), entry.incarnation.clone()))
            .collect()
    }

    pub(super) fn mark_revoked(&self, snapshot: &mut AppliedSnapshot) {
        for generation in self.active.iter().chain(&self.ready) {
            generation.mark_revoked(snapshot);
        }
    }
}

impl Generation {
    fn parse_closure(&mut self) -> Option<()> {
        if self.id.is_empty() {
            return None;
        }
        for entry in std::mem::take(&mut self.closure) {
            if entry.get("kind")?.as_str()? != "ability" {
                continue;
            }
            let entry: AbilityPin = serde_json::from_value(entry).ok()?;
            if entry.incarnation.is_empty()
                || !entry.pin.valid()
                || self
                    .abilities
                    .insert(entry.pin.name.clone(), entry)
                    .is_some()
            {
                return None;
            }
        }
        Some(())
    }

    pub(super) fn requires_cerebellum(&self) -> Option<bool> {
        self.consumers
            .as_ref()
            .map(|modules| modules.iter().any(|id| id == "cerebellum"))
    }

    pub(super) fn includes_incarnation(&self, name: &str, incarnation: &str) -> bool {
        self.abilities
            .get(name)
            .is_some_and(|pin| pin.incarnation == incarnation)
    }

    pub(super) fn matches(
        &self,
        snapshot: &AppliedSnapshot,
        retained: &BTreeMap<String, InstalledPackage>,
    ) -> bool {
        snapshot.generation_id.as_deref() == Some(&self.id)
            && snapshot.packages.len()
                == retained.len()
                    + self
                        .abilities
                        .keys()
                        .filter(|name| !retained.contains_key(*name))
                        .count()
            && self
                .abilities
                .iter()
                .filter(|(name, _)| !retained.contains_key(*name))
                .all(|(name, entry)| {
                    snapshot.packages.get(name).is_some_and(|applied| {
                        applied.incarnation == entry.incarnation && applied.copy.pin == entry.pin
                    })
                })
            && retained.iter().all(|(name, entry)| {
                snapshot.packages.get(name).is_some_and(|applied| {
                    applied.incarnation == entry.incarnation && applied.copy == entry.copy
                })
            })
    }

    fn mark_revoked(&self, snapshot: &mut AppliedSnapshot) {
        for (name, entry) in &mut snapshot.packages {
            let version = entry.copy.pin.version.as_str();
            if self.abilities.get(name).is_none_or(|pin| {
                pin.incarnation != entry.incarnation || pin.pin.version != version
            }) {
                continue;
            }
            entry.revoked |= self.pinned_status.iter().any(|status| {
                status.name == *name
                    && status.version == version
                    && status.stale_since_ms.is_none()
                    && matches!(status.state.as_str(), "revoked" | "tombstoned")
            }) || (self.state == State::Degraded
                && self.error.as_ref().is_some_and(|error| {
                    matches!(error.code.as_str(), "pinned_revoked" | "pinned_tombstoned")
                        && error.name.as_deref() == Some(name)
                        && error.version.as_deref() == Some(version)
                }));
        }
    }
}

#[derive(Deserialize)]
struct Ack {
    generation: AckGeneration,
}

#[derive(Deserialize)]
struct AckGeneration {
    generation_id: String,
    state: State,
}

pub(super) fn ack_matches(reply: &Value, id: &str) -> bool {
    Ack::deserialize(reply).is_ok_and(|ack| {
        ack.generation.generation_id == id
            && matches!(ack.generation.state, State::Ready | State::Active)
    })
}
