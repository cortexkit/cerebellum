//! A name that is public where the person answered can lead to a machine in the
//! home or company network here. These tests ask the decisions, without a browser.

use super::operations::planes;
use super::*;
use crate::agent_grants::{AgentGrant, BrowserTarget, GrantSubject, RefusedAddress};
use crate::authorization::{
    with_standing_caller, Action as BrowserAction, AuthorizationError, AuthorizationRequest,
    GrantStore, Severity, StandingCaller, COMPOSE, MUTATE_DURABLE, OBSERVE,
};
use crate::classification::{
    classify_click, ElementClassificationInput, NodeIdentityInput, NonTypeClassificationInput,
    NonTypeClassificationRecord, TargetKind,
};
use crate::website_access::WebsiteAccessOffer;

const PAGE: &str = "https://www.example.com";
/// Another public name. A form or a link on the page leads there.
const INTRANET: &str = "https://intranet.example.org";
const HERE_AND_NOW: &str = "conversation";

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

fn node(id: u64) -> NodeIdentityInput {
    NodeIdentityInput::new("target", "frame", id)
}

fn control(element: ElementClassificationInput) -> NonTypeClassificationRecord {
    classify_click(&NonTypeClassificationInput::new(1, element, PAGE)).unwrap()
}

/// The button that sends a form of the page to this address.
fn submits_to(origin: &str) -> NonTypeClassificationRecord {
    let button = ElementClassificationInput::new(node(1), TargetKind::Button);
    control(
        button
            .form_owner(node(2))
            .destination(format!("{origin}/send")),
    )
}

fn click(record: &NonTypeClassificationRecord) -> AuthorizationRequest<'_> {
    let severity = Severity::new(record.required_tier.max(2), false, false);
    AuthorizationRequest::click(HERE_AND_NOW, severity, "invocation", CEDAR, record)
}

fn read() -> AuthorizationRequest<'static> {
    AuthorizationRequest::snapshot(HERE_AND_NOW, "invocation", CEDAR)
}

async fn as_cedar<T>(ask: impl FnOnce() -> T) -> T {
    let caller = StandingCaller { holder: cedar() };
    with_standing_caller(Some(caller), async { ask() }).await
}

/// The person's answer on this computer, up to this level.
fn answered_here(desk: &Desk, subject: GrantSubject, offer: WebsiteAccessOffer) {
    let row = AgentGrant {
        id: String::new(),
        holder: cedar(),
        subject,
        browser_target: Some(BrowserTarget::AgentProfile),
        machine_uuid: "machine".into(),
        granted_at_ms: NOW,
        expires_at_ms: None,
        card_ref: Some("card".into()),
        max_level: offer.severity().tier,
        hazards: offer.hazards().to_vec(),
        team_id: None,
        designated_requirement: None,
    };
    desk.grants.upsert(row, NOW).unwrap();
}

/// A desk where Cedar may do this on both sites, on all computers.
async fn with_both(level: &str) -> (Desk, GrantStore) {
    let desk = Desk::ready().await;
    let sites = [PAGE, INTRANET].map(|origin| site(CEDAR, &format!("site:{origin}"), level));
    desk.deliver(&Permission::new(1, sites.to_vec()).sign())
        .await
        .unwrap();
    let store = GrantStore::default().with_agent_grants(desk.grants.clone());
    (desk, store)
}

#[tokio::test]
async fn a_form_goes_to_another_shared_site_only_after_an_answer_on_this_computer() {
    let (desk, store) = with_both("full").await;
    let form = submits_to(INTRANET);
    assert_eq!(form.required_tier, MUTATE_DURABLE);
    let link = control(
        ElementClassificationInput::new(node(1), TargetKind::Anchor)
            .destination(format!("{INTRANET}/")),
    );
    let same_site = submits_to(PAGE);
    as_cedar(|| {
        // Only the page that comes back is checked, and then the form is sent.
        assert_eq!(
            store.authorize_document(click(&form), PAGE, true),
            Err(AuthorizationError::NoGrantForAction {
                attempted_origin: INTRANET.into(),
                required: Severity::new(MUTATE_DURABLE, false, false),
            })
        );
        // Reading and editing is checked before anything is sent, and the page's own
        // address is known.
        assert!(store.authorize_document(click(&link), PAGE, true).is_ok());
        assert!(store
            .authorize_document(click(&same_site), PAGE, true)
            .is_ok());
        let intranet = GrantSubject::Origin(INTRANET.into());
        answered_here(&desk, intranet, WebsiteAccessOffer::Full);
        assert!(store.authorize_document(click(&form), PAGE, true).is_ok());
    })
    .await;
}

/// Whoever allowed the page on another computer didn't allow what it embeds from
/// this computer's network.
#[tokio::test]
async fn a_read_under_a_shared_permission_leaves_embedded_private_pages_out() {
    for level in ["browse", "edit", "full"] {
        let (desk, store) = with_both(level).await;
        as_cedar(|| {
            let read_page = || store.authorize_document(read(), PAGE, true).unwrap();
            assert!(read_page().reads_public_frames_only(), "{level}");
            // One of this computer stands for them, also beside the shared one and
            // when it's less exact.
            let domain = GrantSubject::Domain("example.com".into());
            answered_here(&desk, domain, WebsiteAccessOffer::Browse);
            assert!(!read_page().reads_public_frames_only(), "{level}");
        })
        .await;
    }
}

/// "Eligible public sites" names no page of the local network.
#[tokio::test]
async fn a_read_under_eligible_public_sites_leaves_embedded_private_pages_out() {
    let desk = Desk::new();
    answered_here(&desk, GrantSubject::AllSites, WebsiteAccessOffer::Edit);
    let store = GrantStore::default().with_agent_grants(desk.grants.clone());
    as_cedar(|| {
        let read_page = || store.authorize_document(read(), PAGE, true).unwrap();
        assert!(read_page().reads_public_frames_only());
        let page = GrantSubject::Origin(PAGE.into());
        answered_here(&desk, page, WebsiteAccessOffer::Browse);
        assert!(!read_page().reads_public_frames_only());
    })
    .await;
}

/// What an explicit request for this site is answered with.
async fn request(desk: &Desk, conversation: &str, origin: &str, tier: u8) -> String {
    let planes = planes(desk);
    let (reply, card) = planes
        .management
        .websites
        .open_browser_grant_for_holder(
            conversation,
            vec![origin.into()],
            Vec::new(),
            Some(tier),
            true,
            Some(CEDAR),
            Some(&cedar()),
        )
        .await
        .unwrap();
    let outcome = reply["outcome"].as_str().unwrap().to_owned();
    assert_eq!(card.is_some(), outcome == "consent_pending", "{reply}");
    outcome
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

/// Only a permission that covers local pages settles that the site embeds one.
#[tokio::test]
async fn using_a_site_forgets_an_embedded_local_page_only_with_a_yes_that_covers_it() {
    let desk = Desk::new();
    let store = GrantStore::default().with_agent_grants(desk.grants.clone());
    let use_site = || as_cedar(|| store.authorize_document(read(), PAGE, true).unwrap());
    let notes = &desk.grants.address_refusals;
    let known = || notes.get((&cedar(), HERE_AND_NOW), PAGE);
    as_cedar(|| {
        store.note_address_refusal(HERE_AND_NOW, PAGE, RefusedAddress::EmbeddedPage);
    })
    .await;
    answered_here(&desk, GrantSubject::AllSites, WebsiteAccessOffer::Edit);
    use_site().await;
    assert_eq!(known(), Some(RefusedAddress::EmbeddedPage));
    let site = GrantSubject::Origin(PAGE.into());
    answered_here(&desk, site, WebsiteAccessOffer::Full);
    use_site().await;
    assert_eq!(known(), None);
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

#[test]
fn only_the_newest_refusals_about_an_address_are_kept() {
    let grants = AgentGrants::in_memory(Some("machine".into()));
    let cedar = cedar();
    let refusals = &grants.address_refusals;
    let conversation = |number: u32| format!("conversation {number}");
    for number in 0..300 {
        let address = RefusedAddress::Page;
        refusals.note((&cedar, &conversation(number)), PAGE, address);
    }
    let known = |number| {
        let refused = refusals.get((&cedar, &conversation(number)), PAGE);
        refused.is_some()
    };
    assert!(!known(0) && !known(43));
    assert!(known(44) && known(299));
}
