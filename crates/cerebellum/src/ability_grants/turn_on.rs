//! Process-local filings for attended ability turn-on cards.

mod settlement;

pub use settlement::{
    map_picks, CallAnswer, CallChoices, FreshChoices, Settlement, TurnOnSettlement,
};

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use cerebellum_ability::package::Package;
use tokio::time::Instant;

use super::{card_picks::OfferedPicks, AbilityGrants, Pair, Reach, Stamp, StoreError};
use crate::ability_catalog::reconcile::CatalogIdentity;
use crate::cingulate_client::{
    card::{self, ABILITY_TURN_ON_EXPIRES_MS},
    desk::{DeskSession, Ending, NoCard},
    live_call::SessionKey,
};

const SETTLED_CAP: Duration = Duration::from_secs(30 * 60);

/// A version resolved from the current package, independent of the operation
/// being called. Acts is compared separately because it is not in the digest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AbilityVersion {
    pub ability: String,
    pub reach: Reach,
    pub reach_digest: String,
    pub acts: bool,
}

impl AbilityVersion {
    pub fn from_package(package: &Package) -> Self {
        let manifest = package.manifest();
        Self {
            ability: manifest["name"]
                .as_str()
                .expect("validated ability name")
                .into(),
            reach: serde_json::from_value(manifest["reach"].clone()).expect("validated reach"),
            reach_digest: package.reach_digest().into(),
            acts: card::ability_acts(package),
        }
    }
}

#[derive(Debug)]
pub enum FilingError {
    Store(StoreError),
    Desk(Ending),
}

#[derive(Clone, Debug)]
pub struct FiledTurnOn {
    id: String,
    version: Arc<AbilityVersion>,
    identity: Option<CatalogIdentity>,
    pub offered: Arc<OfferedPicks>,
}

impl FiledTurnOn {
    pub fn ask_id(&self) -> &str {
        &self.id
    }
}

#[derive(Debug)]
struct Filing {
    machine: Option<String>,
    session: SessionKey,
    pair: Pair,
    version: Arc<AbilityVersion>,
    identity: Option<CatalogIdentity>,
    offered: Arc<OfferedPicks>,
    stamp: Stamp,
}

struct Offer {
    filing: Filing,
    expires: Instant,
    settled: Option<Settlement>,
}

impl Offer {
    fn filed(&self, id: String) -> FiledTurnOn {
        FiledTurnOn {
            id,
            version: self.filing.version.clone(),
            identity: self.filing.identity.clone(),
            offered: self.filing.offered.clone(),
        }
    }

    fn finish(&mut self, result: Settlement) {
        self.settled = Some(result);
        self.expires = Instant::now() + SETTLED_CAP;
    }
}

#[derive(Default)]
pub(super) struct Offers(BTreeMap<String, Offer>);

impl Offers {
    fn prune(&mut self) {
        let now = Instant::now();
        self.0.retain(|_, offer| offer.expires > now);
    }

    pub(super) fn remove_ability(&mut self, ability: &str) -> BTreeSet<String> {
        self.prune();
        let mut agents = BTreeSet::new();
        self.0.retain(|_, offer| {
            if offer.filing.pair.ability == ability && offer.settled.is_none() {
                agents.insert(offer.filing.pair.agent_id.clone());
                false
            } else {
                // Keep completed results until delivery is acknowledged.
                true
            }
        });
        agents
    }
}

impl AbilityGrants {
    /// File the checked card when an attended call has no covering grant.
    /// Hold a per-pair filing lock across the RPC, but never hold the store
    /// lock during desk I/O. A revoke can run there and invalidate the stamp.
    pub async fn file_turn_on(
        &self,
        session: &mut DeskSession<'_>,
        package: &Package,
        offered: OfferedPicks,
        alfonso_name: Option<&str>,
    ) -> Result<FiledTurnOn, FilingError> {
        self.file_turn_on_with_identity(session, package, offered, alfonso_name, None)
            .await
    }

    pub(crate) async fn file_turn_on_with_identity(
        &self,
        session: &mut DeskSession<'_>,
        package: &Package,
        offered: OfferedPicks,
        alfonso_name: Option<&str>,
        identity: Option<&CatalogIdentity>,
    ) -> Result<FiledTurnOn, FilingError> {
        let mut offered = offered;
        let agent_id = session
            .agent_id()
            .ok_or(FilingError::Desk(Ending::NoCard(NoCard::NoAgentSession)))?
            .to_owned();
        let version = Arc::new(AbilityVersion::from_package(package));
        let pair = Pair::new(&agent_id, &version.ability);
        let lock = {
            let mut locks = self
                .filings
                .lock()
                .map_err(|_| FilingError::Store(StoreError::Poisoned))?;
            locks.retain(|_, lock| lock.strong_count() > 0);
            let weak = locks.entry(pair.clone()).or_default();
            weak.upgrade().unwrap_or_else(|| {
                let lock = Arc::new(tokio::sync::Mutex::new(()));
                *weak = Arc::downgrade(&lock);
                lock
            })
        };
        let _filing_lock = lock.lock().await;
        // A default such as "All chats" is only for a scope this agent was
        // never granted. When a saved grant (current, narrower or saved by an
        // earlier build) already named the scope, the card preselects nothing
        // there, so the person picks it rather than accepting a default.
        let granted_before = if offered.has_defaults() {
            let mut state = self.lock().map_err(FilingError::Store)?;
            let stored = self.load_locked(&mut state).map_err(FilingError::Store)?;
            self.snapshot_locked(&state, &stored, &pair)
                .row
                .map(|row| row.scopes_granted_before(&version.reach))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        offered.without_defaults(&granted_before);
        // A drain must not see the desk's registry entry before the returned
        // id is bound to the offer that supplies its picks.
        let settlement_lock = session.settlement_lock();
        let _settlement_lock = settlement_lock.lock().await;
        let (subject, card) = match identity {
            Some(identity) => {
                card::catalog_ability_turn_on(&agent_id, alfonso_name, package, &offered, identity)
            }
            None => card::ability_turn_on(&agent_id, alfonso_name, package, &offered),
        };
        let known_ids = session.known_ids_for(&subject);
        let staged = {
            let mut state = self.lock().map_err(FilingError::Store)?;
            state.offers.prune();
            Filing {
                machine: self.machine_uuid.clone(),
                session: session.session_key().clone(),
                stamp: state.stamp(&pair),
                pair,
                version,
                identity: identity.cloned(),
                offered: Arc::new(offered),
            }
        };
        let id = session
            .raise(card, &subject)
            .await
            .map_err(FilingError::Desk)?;
        let mut state = self.lock().map_err(FilingError::Store)?;
        state.offers.prune();
        let busy = FilingError::Desk(Ending::NoCard(NoCard::AbilityCardBusy));
        if let Some(offer) = state.offers.0.get(&id) {
            let bound = &offer.filing;
            if bound.session != staged.session
                || bound.pair != staged.pair
                || bound.version.reach_digest != staged.version.reach_digest
                || bound.version.acts != staged.version.acts
                || bound.identity != staged.identity
            {
                return Err(busy);
            }
            return Ok(offer.filed(id));
        }
        if known_ids.contains(&id) {
            return Err(busy);
        }
        let offer = Offer {
            filing: staged,
            expires: Instant::now() + Duration::from_millis(ABILITY_TURN_ON_EXPIRES_MS),
            settled: None,
        };
        let filed = offer.filed(id.clone());
        state.offers.0.insert(id, offer);
        Ok(filed)
    }
}
