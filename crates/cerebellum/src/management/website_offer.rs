#[cfg(test)]
use super::ManagementPlane;
use super::{PreparedConsent, Question};
use serde_json::{json, Value};

/// The next step a website permission request gives the agent while the
/// person has not answered. Cerebellum never repeats the request for the
/// agent, and a stopped request may have left the page changed.
pub(crate) const WEBSITE_PENDING_REMEDY: &str =
    "Wait for the person's answer. If the request was stopped, re-read before acting.";

/// The whole reply a website permission request gives while it waits for the
/// person, in the agent's own browser and in Your Chrome: approval is
/// pending, the id of the request the person was shown, and the next step.
/// The sites, access levels and choices stay on the card the person reads;
/// what was granted is reported once they answer.
pub(crate) fn website_pending_reply(ask_id: &str) -> Value {
    json!({
        "outcome": "consent_pending",
        "ask_id": ask_id,
        "remedy": WEBSITE_PENDING_REMEDY,
    })
}

#[cfg(test)]
impl ManagementPlane {
    /// Check the prepared reply before raising a card replaces it. An earlier
    /// question shown to nobody must not tell a caller to wait for an answer.
    pub(crate) async fn unreached_browser_grant_for_test(
        &self,
        conversation_key: &str,
        origin: &str,
    ) -> Option<String> {
        let (reply, question) = self
            .open_browser_grant_at_tier(
                conversation_key,
                vec![origin.into()],
                vec![],
                None,
                true,
                None,
            )
            .await
            .unwrap();
        assert!(question.is_some(), "{reply}");
        let previous = reply.get("previous_request")?;
        assert_eq!(previous["disposition"], "not_put_to_anyone", "{reply}");
        let remedy = previous["remedy"].as_str().unwrap().to_lowercase();
        for loop_word in ["ask again", "retry", "wait"] {
            assert!(!remedy.contains(loop_word), "{remedy}");
        }
        Some(previous["ask_id"].as_str().unwrap().to_string())
    }
}

impl Question {
    /// Turn the reply prepared before the card was raised into the reply for
    /// a card that is now waiting under `ask_id`, the id the consent service
    /// gave it. For a website permission request, the prepared reply lists
    /// the requested sites and terms, so it is replaced whole by
    /// [`website_pending_reply`]. Before that, the first site the card asks
    /// about is handed to the codemode call detail, which routes a held call
    /// (and names the site when a route that cannot hold the call refuses it)
    /// without putting it in the reply the agent reads. Sites already covered
    /// are not on the card, so they are never named. Other questions keep
    /// their reply and only take the raised id.
    pub(crate) fn note_pending(&self, ask_id: &str, reply: &mut Value) {
        let PreparedConsent::Browser(pending) = &self.prepared else {
            reply["ask_id"] = json!(ask_id);
            return;
        };
        if let Some(origin) = pending.authorized_origins.first() {
            crate::codemode::origin(origin);
        }
        *reply = website_pending_reply(ask_id);
    }
}
