//! Permissions that a person gave with a mere tap. Approvals says whether that is
//! enough on this computer, and its answer counts only for a moment.

use std::time::Duration;

use super::*;
use crate::authorization::COMPOSE;

pub(crate) const SITE: &str = "https://www.example.com";

pub(crate) fn permission(number: u64) -> Permission {
    Permission::new(number, vec![site(CEDAR, EXAMPLE, "browse")])
}

pub(crate) fn tapped(number: u64) -> Vec<u8> {
    permission(number).sign_with(&tap_key())
}

pub(crate) fn waits(reason: &str) -> Option<(String, Option<String>)> {
    Some(("waiting".into(), Some(reason.into())))
}

pub(crate) fn applied() -> Option<(String, Option<String>)> {
    Some(("applied".into(), None))
}

/// The step waits for whatever else is being done with the permissions, an email for
/// example. The person can change the setting meanwhile.
#[tokio::test(start_paused = true)]
async fn an_answer_that_is_old_when_the_step_begins_lets_nothing_count() {
    for (wait, expected) in [(1, applied()), (3, waits("guard_unavailable"))] {
        let desk = Desk::ready().await;
        desk.setting.say("tap");
        let container = URL_SAFE_NO_PAD.encode(tapped(1));
        let held = desk.grants.fleet.mail().lock().await;
        let released = async {
            tokio::time::sleep(Duration::from_secs(wait)).await;
            drop(held);
        };
        let (delivered, ()) = tokio::join!(desk.grants.deliver_shared(&container), released);
        delivered.unwrap();
        assert_eq!(desk.answer(1), expected, "{wait} seconds");
        assert_eq!(desk.allows(SITE, COMPOSE), wait == 1, "{wait} seconds");
        // The next delivery asks again.
        desk.deliver(&tapped(1)).await.unwrap();
        assert!(desk.allows(SITE, COMPOSE), "{wait} seconds");
    }
}
