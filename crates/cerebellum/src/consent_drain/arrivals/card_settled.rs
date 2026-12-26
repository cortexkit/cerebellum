//! Approvals says on the message bus that one of our cards was settled.
//!
//! The notice carries no answer, and it isn't kept for a reader who is away. It
//! only means that a look at the answers is worthwhile. So it is an ordinary
//! subscription without a saved position, like the one in `turn_hints`, and it is
//! made again after the bus connection was replaced.

use cortexkit_bus_naming::{participant_permissions, AccountNames, Operation};

const PUBLISHER: &str = "cingulate";
const EVENT: &str = "card_settled";

/// The subject of the notices for `reader`, if its credential may subscribe to it.
/// The server refuses any other subject, and the refusal comes late, so it is never
/// tried.
pub(super) fn subject(names: &AccountNames, reader: &str) -> Option<String> {
    // The inbox plays no part: only the exact subject is looked up.
    let grants = participant_permissions(names, "unused", reader, &[]).ok()?;
    subject_with_grant(names, reader, |subject| {
        grants
            .iter()
            .any(|grant| grant.operation == Operation::Subscribe && grant.subject == subject)
    })
}

fn subject_with_grant(
    names: &AccountNames,
    reader: &str,
    can_subscribe: impl Fn(&str) -> bool,
) -> Option<String> {
    names
        .event_subject_with_reader(PUBLISHER, EVENT, 1, reader)
        .ok()
        .filter(|subject| can_subscribe(subject))
}

#[cfg(not(test))]
mod live {
    use super::super::{Changes, Ended};
    use crate::module_runtime::shared_bus::SharedBus;
    use cortexkit_bus_client::{BusClient, ConnectionState};
    use cortexkit_bus_naming::AccountNames;
    use futures_util::{Stream, StreamExt};
    use std::{pin::Pin, sync::Arc, time::Duration};
    use tokio::sync::watch;

    const OPEN_WITHIN: Duration = Duration::from_secs(10);

    pub(crate) struct Notices {
        messages: Pin<Box<dyn Stream<Item = ()> + Send>>,
        replaced: watch::Receiver<u64>,
        state: watch::Receiver<ConnectionState>,
        /// Whether what happened before the subscription was looked at.
        begun: bool,
        _client: Arc<BusClient>,
    }

    impl Notices {
        pub(crate) async fn open(bus: &SharedBus, reader: &str) -> Result<Self, Ended> {
            tokio::time::timeout(OPEN_WITHIN, async {
                let client = bus.acquire().await.map_err(|()| Ended::Lost)?;
                let names = AccountNames::derive(client.acct()).map_err(|_| Ended::Lost)?;
                let subject = super::subject(&names, reader).ok_or(Ended::NotOffered)?;
                let replaced = client.connection_changes();
                let state = client.connection_state();
                let messages = client
                    .connection()
                    .subscribe(&subject)
                    .await
                    .map_err(|_| Ended::Lost)?;
                Ok(Self {
                    messages: Box::pin(messages.map(|_| ())),
                    replaced,
                    state,
                    begun: false,
                    _client: client,
                })
            })
            .await
            .map_err(|_| Ended::Lost)?
        }
    }

    impl Changes for Notices {
        async fn next(&mut self) -> Result<(), Ended> {
            if !std::mem::replace(&mut self.begun, true) {
                return Ok(());
            }
            loop {
                tokio::select! {
                    // The subscription stays on the client that was replaced.
                    _ = self.replaced.changed() => return Err(Ended::Lost),
                    message = self.messages.next() => return message.ok_or(Ended::Lost),
                    // Nobody repeats what was said during an outage.
                    changed = self.state.changed() => {
                        changed.map_err(|_| Ended::Lost)?;
                        if *self.state.borrow() == ConnectionState::Connected {
                            return Ok(());
                        }
                    }
                }
            }
        }
    }
}

/// Look whenever Approvals says that one of our cards was settled.
#[cfg(not(test))]
pub(crate) async fn settled_cards(
    bus: std::sync::Arc<crate::module_runtime::shared_bus::SharedBus>,
    reader: String,
    planes: crate::Planes,
) {
    super::follow(
        || live::Notices::open(&bus, &reader),
        || planes.consent_drain.look(),
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str =
        include_str!("../../../tests/vectors/card-settled-v1.1/cerebellum.cerebellum.subject.txt");

    #[test]
    fn it_listens_to_exactly_the_subject_that_approvals_publishes() {
        let names = AccountNames::derive("box_example").unwrap();
        assert_eq!(
            subject_with_grant(&names, "cerebellum", |_| true).as_deref(),
            Some(SAMPLE)
        );
        // Another module's settled cards are none of our business.
        for foreign in ["broca", "prefrontal"] {
            assert_ne!(
                subject_with_grant(&names, foreign, |_| true).as_deref(),
                Some(SAMPLE)
            );
        }
    }

    #[test]
    fn a_subject_that_the_bus_doesnt_allow_isnt_subscribed_to() {
        let names = AccountNames::derive("box_example").unwrap();
        assert_eq!(
            subject_with_grant(&names, "cerebellum", |asked| {
                assert_eq!(asked, SAMPLE);
                false
            }),
            None
        );
    }

    /// The service gives this right from 0.25.49 on. An older one refuses the
    /// subscription, and answers are then read with the next call.
    #[test]
    fn only_this_module_may_listen_to_its_cards() {
        let names = AccountNames::derive("box_example").unwrap();
        assert_eq!(subject(&names, "cerebellum").as_deref(), Some(SAMPLE));
        assert_eq!(subject(&names, "striatum"), None);
    }
}
