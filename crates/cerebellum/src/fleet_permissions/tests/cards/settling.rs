//! What a signed answer does with an older permission of this computer beside it.

use super::*;
use crate::agent_grants::BrowserTarget;

impl Desk {
    pub(crate) fn says_here(
        &self,
        holder: GrantHolder,
        target: BrowserTarget,
        subject: GrantSubject,
        offer: WebsiteAccessOffer,
    ) {
        let row = AgentGrant {
            id: String::new(),
            holder,
            subject,
            browser_target: Some(target),
            machine_uuid: "machine".into(),
            granted_at_ms: self.clock_now(),
            expires_at_ms: None,
            card_ref: Some("an older card".into()),
            max_level: offer.severity().tier,
            hazards: offer.hazards().to_vec(),
            team_id: None,
            designated_requirement: None,
        };
        self.grants.upsert(row, self.clock_now()).unwrap();
    }

    pub(crate) fn older_rows(&self) -> Vec<(String, GrantSubject, BrowserTarget)> {
        let rows = self.rows_of_this_computer().into_iter();
        rows.map(|row| {
            let agent = row.holder.agent_id().to_owned();
            (agent, row.subject, row.browser_target.unwrap())
        })
        .collect()
    }
}

#[tokio::test]
async fn an_older_permission_stays_beside_a_signed_one_that_doesnt_cover_it() {
    let desk = Desk::ready().await;
    let com = domain("example.com");
    desk.says_here(cedar(), BrowserTarget::AgentProfile, com.clone(), Full);
    let permission = permission(vec![site(CEDAR, EXAMPLE, "edit")], desk.clock_now());
    let taken = desk
        .grants
        .take_in_answer(
            &[enclosed(&permission)],
            Some(&choice(CEDAR, slice::from_ref(&com), Edit)),
            true,
        )
        .await;
    assert!(matches!(taken, Enclosed::InForce(_)), "{taken:?}");
    assert_eq!(desk.older_rows().len(), 1, "a higher level");

    // What was said here isn't deleted by an answer on another computer.
    let desk = Desk::ready().await;
    desk.says_here(cedar(), BrowserTarget::AgentProfile, com, Browse);
    desk.deliver(&permission).await.unwrap();
    assert_eq!(desk.grants.shared_rows().len(), 1);
    assert_eq!(desk.older_rows().len(), 1, "an answer elsewhere");
}
