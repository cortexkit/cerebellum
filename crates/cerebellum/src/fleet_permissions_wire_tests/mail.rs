//! What the health of the running service says about the records for Apple Mail.

use super::signed_mail::*;
use super::*;
use crate::fleet_permissions::tests::mail::{email_to, no, with, Verdict::*, ACME, BOSS};

/// Several things can be wrong at once, and none hides another.
#[tokio::test]
async fn health_says_everything_the_most_serious_first() {
    let mut browser = no_email(one(CEDAR), None);
    browser.subject.id = "browser".into();
    let mut ahead = no(11, one(CEDAR), "exact:boss@acme.com");
    // Up to 48 hours ahead it would count at once.
    ahead.issued_at_ms = NOW + 3 * 24 * 60 * 60 * 1_000;
    let mut desk = with(&[
        no(9, one(CEDAR), ACME).sign_in_a_later_form(),
        No::new(10, vec![browser]).sign(),
        ahead.sign(),
    ])
    .await;
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);
    std::fs::remove_file(desk.mark()).unwrap();
    desk.restart();
    desk.run_outbox(false).await;
    let health = desk.health();
    let parts = [
        "update Browser and Computer Use",
        "its date lies ahead",
        "has no effect on this computer",
        "This computer may have missed a change from your other computers.",
    ];
    assert_eq!(health.len(), parts.len(), "{health:?}");
    for (text, part) in health.iter().zip(parts) {
        assert!(text.contains(part), "{part}: {text}");
    }
    let said = super::operations::health(&super::operations::planes(&desk));
    assert!(health.iter().all(|text| said.contains(text)), "{said}");

    // Its time comes 48 hours before its date.
    desk.clock.advance_ms(24 * 60 * 60 * 1_000);
    desk.run_outbox(true).await;
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Refused);
    assert_eq!(desk.health().len(), parts.len() - 1);
}
