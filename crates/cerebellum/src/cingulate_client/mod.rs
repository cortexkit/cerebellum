//! Cerebellum's client for Cingulate, the consent module.
//!
//! Cerebellum raises its permission cards (browser site access, app control,
//! takeover, login import and capture, profile re-identification and stuck
//! profile clearance) as Cingulate `consent` cards, over a route it opens
//! itself under the calling agent's session scope while it holds that agent's
//! call. The contract is Cingulate's `consent-requester-v2`; its served
//! vectors are copied under `tests/vectors/consent-requester-v2/`.
//!
//! - [`wire`]: request bodies, refusal codes and requester records.
//! - [`route`]: the route interfaces and the daemon-backed opener.
//! - [`live_call`]: the proof that a live inbound call is held, without which
//!   no route is opened.
//! - [`card`]: the card bodies cerebellum's builders render, as
//!   `consent.request` params.
//!
//! Before this client, cards were sent on the "reverse elicitation lane": as
//! `elicitation/create` requests back along the route of core's inbound call,
//! answered by whoever held that route. Several comments and tests here
//! compare against what that path sent, because the phone must keep seeing
//! the same cards.
//! - [`desk`]: raising, waiting in the call, detaching, withdrawing, and
//!   applying late answers from the answers feed.
//! - [`subject`]: the one subject string per card kind that a card is filed
//!   under, so a second call asking the same thing joins the open card.

#[cfg(test)]
pub(crate) use cerebellum_permissions::cingulate_client::answer_time;
pub use cerebellum_permissions::cingulate_client::{
    card, desk, features, live_call, subject, wire,
};

/// Routes the consent rules can open and use.
pub mod route {
    pub use crate::cingulate_daemon::DaemonCingulate;
    pub use cerebellum_permissions::cingulate_client::route::{
        BoxFuture, CallError, CingulateOpener, CingulateRoute,
    };
}

#[doc(hidden)]
pub use cerebellum_permissions::cingulate_client::{
    double, vector, Reply, ScriptedAnswer, ScriptedCingulate,
};
#[cfg(test)]
pub(crate) mod own_cards_vectors;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod vectors;

#[cfg(test)]
pub(crate) mod worker_vectors;
