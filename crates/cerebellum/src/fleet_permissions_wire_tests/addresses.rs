//! What a request for a site is answered with after a page or a form turned out to lead
//! to a private address here. These tests ask the running service, without a browser.

use super::operations::planes;
use super::*;
use crate::agent_grants::GrantSubject;
use crate::authorization::{
    Action as BrowserAction, AuthorizationError, AuthorizationRequest, GrantStore, COMPOSE, OBSERVE,
};
use crate::classification::{ElementClassificationInput, TargetKind};
use crate::fleet_permissions::tests::addresses::{
    answered_here, as_cedar, click, control, node, read, submits_to, with_both, HERE_AND_NOW,
    INTRANET, PAGE,
};
use crate::website_access::WebsiteAccessOffer;

/// What an explicit request for this site is answered with.
async fn request(desk: &Desk, conversation: &str, origin: &str, tier: u8) -> String {
    let planes = planes(desk);
    let facts = crate::test_support::head_website_facts(conversation, CEDAR);
    let (reply, card) = planes
        .management
        .websites
        .open_browser_grant_on(&facts, vec![origin.into()], Vec::new(), Some(tier), true)
        .await
        .unwrap();
    let outcome = reply["outcome"].as_str().unwrap().to_owned();
    assert_eq!(card.is_some(), outcome == "consent_pending", "{reply}");
    outcome
}

#[tokio::test(start_paused = true)]
async fn only_a_matching_shared_row_waits_for_the_first_book_before_asking() {
    let mut desk = Desk::ready().await;
    let allowed = Permission::new(1, vec![site(CEDAR, EXAMPLE, "browse")]);
    desk.deliver(&allowed.sign()).await.unwrap();
    assert!(desk.allows(PAGE, COMPOSE));
    desk.restart();
    assert!(!desk.allows(PAGE, COMPOSE));
    let started = tokio::time::Instant::now();
    assert_eq!(
        request(&desk, "unrelated", INTRANET, COMPOSE).await,
        "consent_pending"
    );
    assert_eq!(started.elapsed(), std::time::Duration::ZERO);
    let (answer, ()) = tokio::join!(request(&desk, "waiting", PAGE, COMPOSE), async {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        desk.hear().await;
    });
    assert_eq!(answer, "granted");
    assert_eq!(started.elapsed(), std::time::Duration::from_secs(1));
    desk.restart();
    let started = tokio::time::Instant::now();
    assert_eq!(
        request(&desk, "no-book", PAGE, COMPOSE).await,
        "consent_pending"
    );
    assert_eq!(started.elapsed(), std::time::Duration::from_secs(5));
    assert!(!desk.allows(PAGE, COMPOSE));
}

/// What Cedar does when the page turns out to have a private address, or when a form
/// would go to one that nobody has checked.
#[derive(Clone, Copy, Debug)]
enum Refused {
    Navigation,
    Reading,
    Clicking,
    /// Also into a frame, which has an address of its own.
    Typing,
    SendingAForm,
}

impl Refused {
    /// The site that was refused, and the level that was missing.
    fn happens(self, store: &GrantStore) -> (&'static str, u8) {
        let button = control(ElementClassificationInput::new(node(1), TargetKind::Other));
        let form = submits_to(INTRANET);
        let (request, public) = match self {
            Self::Navigation => {
                let severity = BrowserAction::Navigate.floor();
                let request =
                    AuthorizationRequest::navigate(HERE_AND_NOW, severity, "invocation", CEDAR);
                (request, false)
            }
            Self::Reading => (read(), false),
            Self::Clicking => (click(&button), false),
            Self::Typing => {
                let mut request = click(&button);
                request.action = BrowserAction::Type;
                (request, false)
            }
            Self::SendingAForm => (click(&form), true),
        };
        let refusal = store.authorize_document(request, PAGE, public).unwrap_err();
        let AuthorizationError::NoGrantForAction {
            attempted_origin,
            required,
        } = refusal
        else {
            panic!("{self:?}: {refusal:?}");
        };
        let site = match self {
            Self::SendingAForm => INTRANET,
            _ => PAGE,
        };
        assert_eq!(attempted_origin, site, "{self:?}");
        (site, required.tier)
    }
}

/// Without this the Fonso is refused, asks, hears "granted", and is refused again,
/// and the person never gets a card.
#[tokio::test]
async fn a_request_after_a_refusal_about_the_address_raises_a_card() {
    for refused in [
        Refused::Navigation,
        Refused::Reading,
        Refused::Clicking,
        Refused::Typing,
        Refused::SendingAForm,
    ] {
        let (desk, store) = with_both("full").await;
        for origin in [PAGE, INTRANET] {
            let before = request(&desk, HERE_AND_NOW, origin, COMPOSE).await;
            assert_eq!(before, "granted", "{refused:?}");
        }
        let (site, tier) = as_cedar(|| refused.happens(&store)).await;
        let other = if site == PAGE { INTRANET } else { PAGE };
        let after = request(&desk, HERE_AND_NOW, site, tier).await;
        assert_eq!(after, "consent_pending", "{refused:?}");
        for (conversation, origin) in [("another", site), (HERE_AND_NOW, other)] {
            let reply = request(&desk, conversation, origin, tier).await;
            assert_eq!(reply, "granted", "{refused:?}: {conversation} {origin}");
        }

        // The answer is one of this computer, which counts at every address.
        let answer = GrantSubject::Origin(site.into());
        answered_here(&desk, answer, WebsiteAccessOffer::Full);
        let answered = request(&desk, HERE_AND_NOW, site, tier).await;
        assert_eq!(answered, "granted", "{refused:?}");
    }
}

#[tokio::test]
async fn eligible_public_sites_need_a_card_after_such_a_refusal_as_well() {
    let desk = Desk::new();
    answered_here(&desk, GrantSubject::AllSites, WebsiteAccessOffer::Edit);
    let store = GrantStore::default().with_agent_grants(desk.grants.clone());
    as_cedar(|| Refused::Reading.happens(&store)).await;
    let after = request(&desk, HERE_AND_NOW, PAGE, OBSERVE).await;
    assert_eq!(after, "consent_pending");
    assert_eq!(request(&desk, "another", PAGE, OBSERVE).await, "granted");
    // The site has a public address again.
    as_cedar(|| store.authorize_document(read(), PAGE, true).unwrap()).await;
    let used = request(&desk, HERE_AND_NOW, PAGE, OBSERVE).await;
    assert_eq!(used, "granted");
}

#[tokio::test]
async fn a_refusal_for_another_reason_changes_no_request() {
    let (desk, store) = with_both("browse").await;
    let form = submits_to(PAGE);
    as_cedar(|| {
        for public in [true, false] {
            assert!(store
                .authorize_document(click(&form), PAGE, public)
                .is_err());
        }
    })
    .await;
    let reply = request(&desk, HERE_AND_NOW, PAGE, COMPOSE).await;
    assert_eq!(reply, "granted", "the level was missing, not the address");
}
