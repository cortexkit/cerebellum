//! A name that is public where the person answered can lead to a machine in the
//! home or company network here. These tests ask the decisions, without a browser.

use super::*;
use crate::agent_grants::{AgentGrant, BrowserTarget, GrantSubject, RefusedAddress};
use crate::authorization::{
    with_standing_caller, AuthorizationError, AuthorizationRequest, GrantStore, Severity,
    StandingCaller, MUTATE_DURABLE,
};
use crate::classification::{
    classify_click, ElementClassificationInput, NodeIdentityInput, NonTypeClassificationInput,
    NonTypeClassificationRecord, TargetKind,
};
use crate::website_access::WebsiteAccessOffer;

pub const PAGE: &str = "https://www.example.com";

/// Another public name. A form or a link on the page leads there.
pub const INTRANET: &str = "https://intranet.example.org";

pub const HERE_AND_NOW: &str = "conversation";

pub fn node(id: u64) -> NodeIdentityInput {
    NodeIdentityInput::new("target", "frame", id)
}

pub fn control(element: ElementClassificationInput) -> NonTypeClassificationRecord {
    classify_click(&NonTypeClassificationInput::new(1, element, PAGE)).unwrap()
}

/// The button that sends a form of the page to this address.
pub fn submits_to(origin: &str) -> NonTypeClassificationRecord {
    let button = ElementClassificationInput::new(node(1), TargetKind::Button);
    control(
        button
            .form_owner(node(2))
            .destination(format!("{origin}/send")),
    )
}

pub fn click(record: &NonTypeClassificationRecord) -> AuthorizationRequest<'_> {
    let severity = Severity::new(record.required_tier.max(2), false, false);
    AuthorizationRequest::click(HERE_AND_NOW, severity, "invocation", CEDAR, record)
}

pub fn read() -> AuthorizationRequest<'static> {
    AuthorizationRequest::snapshot(HERE_AND_NOW, "invocation", CEDAR)
}

pub async fn as_cedar<T>(ask: impl FnOnce() -> T) -> T {
    let caller = StandingCaller { holder: cedar() };
    with_standing_caller(Some(caller), async { ask() }).await
}

/// The person's answer on this computer, up to this level.
pub fn answered_here(desk: &Desk, subject: GrantSubject, offer: WebsiteAccessOffer) {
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
pub async fn with_both(level: &str) -> (Desk, GrantStore) {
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

#[tokio::test]
async fn a_signed_all_sites_grant_from_another_computer_only_reads_chat_sites() {
    use crate::authorization::{COMPOSE, MUTATE_REVERSIBLE, OBSERVE};
    let desk = Desk::elsewhere().await;
    let origin = "https://workspace.slack.com";
    let public = site(CEDAR, "public", "edit");
    desk.deliver(&Permission::new(1, vec![public.clone()]).sign())
        .await
        .unwrap();
    assert!(desk.allows(origin, OBSERVE));
    assert!(!desk.allows(origin, COMPOSE));
    assert!(!desk.allows(origin, MUTATE_REVERSIBLE));
    assert!(desk.allows(PAGE, MUTATE_REVERSIBLE));

    let named = site(CEDAR, "domain:slack.com", "edit");
    desk.deliver(&Permission::new(2, vec![public, named]).sign())
        .await
        .unwrap();
    assert!(desk.allows(origin, COMPOSE));
    assert!(desk.allows(origin, MUTATE_REVERSIBLE));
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
