//! Process-local filings for attended ability turn-on cards.

mod mail_filing;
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
pub(crate) enum FilingError {
    Store(StoreError),
    Desk(Ending),
    Mail(super::GuardRefusal),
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

struct Filing {
    machine: Option<String>,
    session: SessionKey,
    pair: Pair,
    version: Arc<AbilityVersion>,
    identity: Option<CatalogIdentity>,
    offered: Arc<OfferedPicks>,
    stamp: Stamp,
    mail: Option<super::mail_limit::Permit>,
}

struct Offer {
    filing: Filing,
    expires: Instant,
    settled: Option<Settlement>,
    provisional: bool,
    ending: Option<Arc<MailOfferEnd>>,
}

#[derive(Default)]
pub(super) struct MailOfferEnd {
    state: std::sync::atomic::AtomicU8,
    wake: tokio::sync::Notify,
}

impl MailOfferEnd {
    fn ended(&self) -> bool {
        self.state.load(std::sync::atomic::Ordering::Acquire) == 1
    }

    pub(super) fn retire(&self) {
        self.end_as(1);
    }

    fn finish(&self) {
        self.end_as(2);
    }

    fn end_as(&self, ending: u8) {
        if self
            .state
            .compare_exchange(
                0,
                ending,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_ok()
        {
            self.wake.notify_one();
        }
    }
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
        if let Some(ending) = &self.ending {
            ending.finish();
        }
        self.settled = Some(result);
        self.expires = Instant::now() + SETTLED_CAP;
    }

    fn retired(&self) -> bool {
        self.ending.as_ref().is_some_and(|ending| ending.ended())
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
                if let Some(ending) = &offer.ending {
                    ending.retire();
                    offer.finish(Settlement::AbilityChanged);
                    return true;
                }
                false
            } else {
                // Keep completed results until delivery is acknowledged.
                true
            }
        });
        agents
    }

    pub(super) fn remove_agent(&mut self, agent: &str) {
        self.0.retain(|_, offer| {
            if offer.filing.pair.agent_id != agent || offer.settled.is_some() {
                return true;
            }
            if let Some(ending) = &offer.ending {
                ending.retire();
                offer.finish(Settlement::AbilityChanged);
                return true;
            }
            false
        });
    }
}

impl AbilityGrants {
    fn pair_filing_lock(&self, pair: &Pair) -> Result<Arc<tokio::sync::Mutex<()>>, FilingError> {
        let mut locks = self
            .filings
            .lock()
            .map_err(|_| FilingError::Store(StoreError::Poisoned))?;
        locks.retain(|_, lock| lock.strong_count() > 0);
        let weak = locks.entry(pair.clone()).or_default();
        Ok(weak.upgrade().unwrap_or_else(|| {
            let lock = Arc::new(tokio::sync::Mutex::new(()));
            *weak = Arc::downgrade(&lock);
            lock
        }))
    }

    /// File the checked card when an attended call has no covering grant.
    /// Hold a per-pair filing lock across the RPC, but never hold the store
    /// lock during desk I/O. A revoke can run there and invalidate the stamp.
    #[cfg(test)]
    pub(crate) async fn file_turn_on(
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
        let agent_id = session
            .agent_id()
            .ok_or(FilingError::Desk(Ending::NoCard(NoCard::NoAgentSession)))?
            .to_owned();
        let version = Arc::new(AbilityVersion::from_package(package));
        if super::mail_limit::broad(&version.reach) {
            return Err(FilingError::Mail(self.mail_refusal(&agent_id)));
        }
        let pair = Pair::new(&agent_id, &version.ability);
        let lock = self.pair_filing_lock(&pair)?;
        let _filing_lock = lock.lock().await;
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
                mail: None,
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
            provisional: false,
            ending: None,
        };
        let filed = offer.filed(id.clone());
        state.offers.0.insert(id, offer);
        Ok(filed)
    }
}
