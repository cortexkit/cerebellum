use super::{
    AbilityGrants, AbilityVersion, FiledTurnOn, Filing, FilingError, MailOfferEnd, Offer, Pair,
};
use crate::{
    ability_catalog::reconcile::CatalogIdentity,
    ability_grants::{card_picks::OfferedPicks, mail_limit::AdmittedCall},
    cingulate_client::{
        card::{self, CardRequest, ABILITY_TURN_ON_EXPIRES_MS},
        desk::{program, ConsentDesk, DeskSession, Ending, MailCardAttempt, NoCard},
        live_call::LiveCall,
        route::BoxFuture,
    },
    consent_drain::ConsentDrain,
};
use cerebellum_ability::package::Package;
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{oneshot, Mutex},
    time::Instant,
};

const CARD_LIFETIME: Duration = Duration::from_millis(ABILITY_TURN_ON_EXPIRES_MS);

impl AbilityGrants {
    pub async fn file_mail_turn_on(
        self: &Arc<Self>,
        (desk, drain, live): (&Arc<ConsentDesk>, &Arc<ConsentDrain>, &Arc<LiveCall>),
        package: &Package,
        offered: OfferedPicks,
        name: Option<&str>,
        identity: Option<&CatalogIdentity>,
        (mail, spawn): (Arc<AdmittedCall>, impl FnOnce(BoxFuture<'static, ()>)),
    ) -> Result<FiledTurnOn, FilingError> {
        let owner = live
            .agent_id()
            .filter(|owner| *owner == mail.owner())
            .ok_or(FilingError::Desk(Ending::NoCard(NoCard::NoAgentSession)))?;
        let version = Arc::new(AbilityVersion::from_package(package));
        let pair = Pair::new(owner, &version.ability);
        let (subject, card) = match identity {
            Some(identity) => {
                card::catalog_ability_turn_on(owner, name, package, &offered, identity)
            }
            None => card::ability_turn_on(owner, name, package, &offered),
        };
        let request = Request {
            pair,
            version,
            offered: Arc::new(offered),
            identity: identity.cloned(),
            subject,
            card,
        };
        let (mut deliver, answer) = oneshot::channel();
        let (store, desk, drain, live) = (self.clone(), desk.clone(), drain.clone(), live.clone());
        spawn(Box::pin(async move {
            if let Err(error) = request
                .run(&store, (&desk, &drain, &live), mail, &mut deliver)
                .await
            {
                let _ = deliver.send(Err(error));
            }
        }));
        let (filed, accept) = answer.await.map_err(|_| stopped())??;
        accept.send(()).map_err(|_| stopped())?;
        Ok(filed)
    }
}

type Delivery = oneshot::Sender<Result<(FiledTurnOn, oneshot::Sender<()>), FilingError>>;
type RetirementNotice = (Arc<MailOfferEnd>, Instant);

struct Request {
    pair: Pair,
    version: Arc<AbilityVersion>,
    offered: Arc<OfferedPicks>,
    identity: Option<CatalogIdentity>,
    subject: String,
    card: CardRequest,
}

impl Request {
    async fn run(
        self,
        store: &Arc<AbilityGrants>,
        (desk, drain, live): (&ConsentDesk, &ConsentDrain, &LiveCall),
        mail: Arc<AdmittedCall>,
        deliver: &mut Delivery,
    ) -> Result<(), FilingError> {
        let filing_lock = store.pair_filing_lock(&self.pair)?;
        let mut session = tokio::select! {
            biased;
            () = deliver.closed() => return Err(stopped()),
            opened = desk.session(live) => opened.map_err(|error| FilingError::Desk(Ending::of_refusal(&error)))?,
        };
        let filing_guard = tokio::select! {
            biased;
            () = deliver.closed() => return Err(stopped()),
            locked = tokio::time::timeout_at(mail.cutoff, filing_lock.lock_owned()) => {
                locked.map_err(|_| FilingError::Mail(store.mail_refusal(mail.owner())))?
            }
        };
        let settlement = session.settlement_lock();
        let (id, created) = self
            .request(store, &mail, deliver, &mut session, &settlement)
            .await?;
        let filed = self
            .promote(store, &mail, deliver, &mut session, &settlement, &id)
            .await;
        drop(mail);
        // Keep the filing lock until the waiting call has taken the offered id.
        let (accept, accepted) = oneshot::channel();
        match filed {
            Ok((filed, signal)) => {
                // Sending is synchronous; replace the sender so failures before
                // this point can still report their typed result to the caller.
                let sender = std::mem::replace(deliver, oneshot::channel().0);
                if sender.send(Ok((filed, accept))).is_ok() && accepted.await.is_ok() {
                    // This waiter does not keep a consent route or a Mail hold.
                    drop(session);
                    drop(filing_guard);
                    if let Some((ending, expires)) = signal {
                        if tokio::time::timeout_at(expires, ending.wake.notified())
                            .await
                            .is_ok()
                            && ending.ended()
                        {
                            desk.note_taken_back(&id);
                            drain.look();
                        }
                    }
                    return Ok(());
                }
            }
            Err(error) => {
                if created {
                    let _settling = settlement.lock().await;
                    let retired = retire_offer(store, &id);
                    drop(filing_guard);
                    let sender = std::mem::replace(deliver, oneshot::channel().0);
                    let _ = sender.send(Err(error));
                    session.withdraw_mail_filing(&id, retired).await;
                    return Ok(());
                }
                return Err(error);
            }
        }
        if created {
            let _settling = settlement.lock().await;
            let retired = retire_offer(store, &id);
            drop(filing_guard);
            session.withdraw_mail_filing(&id, retired).await;
        }
        Err(stopped())
    }

    async fn request(
        &self,
        store: &Arc<AbilityGrants>,
        mail: &Arc<AdmittedCall>,
        deliver: &mut Delivery,
        session: &mut DeskSession<'_>,
        settlement: &Mutex<()>,
    ) -> Result<(String, bool), FilingError> {
        let mut english = false;
        loop {
            prepare(store, mail, deliver).await?;
            let _settling = settle_within(store, mail, deliver, settlement).await?;
            let known_ids = session.known_ids_for(&self.subject);
            let mut stamp = None;
            let mut retry_in_english = false;
            let expires = Instant::now() + CARD_LIFETIME;
            let result = session
                .raise_mail_turn_on(
                    self.card.clone(),
                    &self.subject,
                    MailCardAttempt {
                        in_english: english,
                        retry_in_english: &mut retry_in_english,
                        expires,
                        reserve: &mut || {
                            let stopped = Ending::NoCard(NoCard::CallEnded);
                            if program::person_stopped()
                                || deliver.is_closed()
                                || Instant::now() >= mail.cutoff
                            {
                                return Err(stopped);
                            }
                            let state = store.grants.try_lock().ok_or_else(|| stopped.clone())?;
                            let flight = mail.hold(&state.mail).map_err(|_| stopped)?;
                            stamp = Some(state.stamp(&self.pair));
                            Ok(flight)
                        },
                    },
                )
                .await;
            let id = match result {
                Ok(id) => id,
                Err(_) if retry_in_english => {
                    english = true;
                    continue;
                }
                Err(Ending::NoCard(NoCard::CallEnded))
                    if stamp.is_none()
                        && session.is_held()
                        && !deliver.is_closed()
                        && !program::person_stopped() =>
                {
                    continue
                }
                Err(ending) => return Err(FilingError::Desk(ending)),
            };
            let mut state = store.lock().map_err(FilingError::Store)?;
            state.offers.prune();
            let busy = FilingError::Desk(Ending::NoCard(NoCard::AbilityCardBusy));
            if let Some(offer) = state.offers.0.get(&id) {
                let binding = &offer.filing;
                if offer.provisional
                    || offer.settled.is_some()
                    || offer.retired()
                    || binding.session != *session.session_key()
                    || binding.pair != self.pair
                    || *binding.version != *self.version
                    || binding.identity != self.identity
                    || binding
                        .mail
                        .as_ref()
                        .is_none_or(|permit| state.mail.still_same_call(permit).is_err())
                {
                    return Err(busy);
                }
                return Ok((id, false));
            }
            if known_ids.contains(&id) {
                return Err(busy);
            }
            let offer = Offer {
                filing: Filing {
                    machine: store.machine_uuid.clone(),
                    session: session.session_key().clone(),
                    pair: self.pair.clone(),
                    version: self.version.clone(),
                    identity: self.identity.clone(),
                    offered: self.offered.clone(),
                    stamp: stamp.expect("filed after reservation"),
                    mail: Some(mail.permit().clone()),
                },
                expires,
                settled: None,
                provisional: true,
                ending: None,
            };
            state.offers.0.insert(id.clone(), offer);
            return Ok((id, true));
        }
    }

    async fn promote(
        &self,
        store: &Arc<AbilityGrants>,
        mail: &Arc<AdmittedCall>,
        deliver: &mut Delivery,
        session: &mut DeskSession<'_>,
        settlement: &Mutex<()>,
        id: &str,
    ) -> Result<(FiledTurnOn, Option<RetirementNotice>), FilingError> {
        loop {
            prepare(store, mail, deliver).await?;
            let _settling = settle_within(store, mail, deliver, settlement).await?;
            let Some(mut state) = store.grants.try_lock() else {
                continue;
            };
            if program::person_stopped() || deliver.is_closed() || !session.is_held() {
                return Err(stopped());
            }
            if Instant::now() >= mail.cutoff {
                return Err(FilingError::Mail(state.mail.refusal(mail.owner())));
            }
            if mail.check(&state.mail).is_err() {
                continue;
            }
            let stamp = state.stamp(&self.pair);
            let Some(offer) = state.offers.0.get_mut(id).filter(|offer| {
                offer.settled.is_none()
                    && !offer.retired()
                    && offer.expires > Instant::now()
                    && offer.filing.stamp == stamp
            }) else {
                return Err(FilingError::Mail(
                    crate::ability_grants::GuardRefusal::GrantChanged,
                ));
            };
            let signal = if offer.provisional {
                offer.provisional = false;
                let ending = Arc::new(MailOfferEnd::default());
                offer.ending = Some(ending.clone());
                Some((ending, offer.expires))
            } else {
                None
            };
            let filed = offer.filed(id.to_owned());
            if let Some((ending, _)) = &signal {
                state.mail.watch_offer(mail.owner(), ending);
            }
            return Ok((filed, signal));
        }
    }
}

async fn prepare(
    store: &Arc<AbilityGrants>,
    mail: &Arc<AdmittedCall>,
    deliver: &mut Delivery,
) -> Result<(), FilingError> {
    tokio::select! {
        biased;
        () = deliver.closed() => Err(stopped()),
        prepared = store.prepare_mail_review(mail, false) => prepared.map_err(FilingError::Mail),
    }
}

async fn settle_within<'a>(
    store: &AbilityGrants,
    mail: &AdmittedCall,
    deliver: &mut Delivery,
    settlement: &'a Mutex<()>,
) -> Result<tokio::sync::MutexGuard<'a, ()>, FilingError> {
    tokio::select! {
        biased;
        () = deliver.closed() => Err(stopped()),
        guard = tokio::time::timeout_at(mail.cutoff, settlement.lock()) => guard.map_err(|_| FilingError::Mail(store.mail_refusal(mail.owner()))),
    }
}

fn stopped() -> FilingError {
    FilingError::Desk(Ending::NoCard(NoCard::CallEnded))
}

/// Called with the session's settlement lock held.
fn retire_offer(store: &AbilityGrants, id: &str) -> bool {
    let Ok(mut state) = store.lock() else {
        return false;
    };
    if state
        .offers
        .0
        .get(id)
        .is_some_and(|offer| offer.settled.is_some())
    {
        return false;
    }
    state.offers.0.remove(id);
    true
}
