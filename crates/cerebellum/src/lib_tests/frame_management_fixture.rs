use std::sync::Arc;

use cerebellum_computer::platform::TargetResolution;

use crate::computer_capability::apps::TargetResolver;
use crate::management::ManagementPlane;

/// A resolver that answers without consulting the machine. Tests of frame
/// routing should not depend on which applications happen to be running.
pub(crate) struct NothingRunning;

impl TargetResolver for NothingRunning {
    fn resolve(&self, _bundle_identity: &str) -> TargetResolution {
        TargetResolution::NotRunning
    }
}

pub(crate) fn test_management_plane() -> Arc<ManagementPlane> {
    Arc::new(ManagementPlane::new(Arc::new(NothingRunning)))
}

/// A site permission question offers a 30-minute grant only when the
/// requesting agent and the computer that will record it are both known.
#[cfg(test)]
pub(crate) async fn conversation_sites(
    origin: &str,
    hazard: crate::authorization::HazardClass,
) -> crate::website_grants::Websites {
    use crate::browser_standing_grants::{InMemoryStandingGrantStorage, StandingBrowserGrants};
    use crate::cingulate_client::desk::Ending;
    use crate::website_grants::{BrowserGrantChoice, BrowserGrantSettlement};
    let standing = StandingBrowserGrants::open(
        Arc::new(InMemoryStandingGrantStorage::new()),
        Some("test-machine".into()),
    );
    let sites = ManagementPlane::new(Arc::new(NothingRunning))
        .websites
        .with_standing_browser_grants(Arc::new(standing));
    let facts = crate::test_support::head_website_facts("conversation", "test-project");
    let question = sites
        .browser_grant_question_for_test(&facts, vec![origin.into()], vec![hazard])
        .await;
    let choice = BrowserGrantChoice::SiteThirtyMinutes;
    let answer = Ending::Granted {
        choice_id: choice.option_id().into(),
    };
    assert_eq!(
        sites
            .settle_browser_grant_outcome(&question.ask_id, Some(&answer))
            .await,
        BrowserGrantSettlement::Granted(choice)
    );
    sites
}
