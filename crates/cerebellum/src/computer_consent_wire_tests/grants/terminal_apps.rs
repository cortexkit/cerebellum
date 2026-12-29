use super::{app_planes, Running};
use crate::ability_grants::card_text::FleetIdentity;
use crate::cingulate_client::route::BoxFuture;
use crate::computer_grants::terminal_apps::FIXTURE as TERMINAL;
use crate::computer_grants::tests::cards::{approve_settings_fixture_card, grants};
use crate::computer_grants::tests::terminal_apps::{need, EDITOR, FONSO};
use crate::computer_grants::tests::{CardService, TestCarrier};
use crate::login_capture::vault::{CookieVault, VaultReachError, VaultRoute};
use crate::Planes;
use serde_json::json;
use std::sync::Arc;

#[derive(Clone)]
struct Names;

impl CookieVault for Names {
    fn open(&self) -> BoxFuture<'_, Result<Box<dyn VaultRoute>, VaultReachError>> {
        Box::pin(async { Ok(Box::new(Names) as Box<dyn VaultRoute>) })
    }
}

impl VaultRoute for Names {
    fn call<'a>(
        &'a mut self,
        _request: &'a [u8],
    ) -> BoxFuture<'a, Result<Vec<u8>, VaultReachError>> {
        Box::pin(async {
            Ok(serde_json::to_vec(
                &json!({"result":{"token":"fleet","agents":[{"agentId":FONSO,"displayName":"Cedar"}]}}),
            )
            .unwrap())
        })
    }
}

#[tokio::test]
async fn a_terminals_card_says_that_the_fonso_can_run_commands() {
    for (app, named, said) in [
        (
            TERMINAL,
            true,
            Some("In a terminal, Cedar can run any command as you."),
        ),
        (
            TERMINAL,
            false,
            Some("In a terminal, this Fonso can run any command as you."),
        ),
        (EDITOR, true, None),
    ] {
        let service = CardService::new();
        let mut planes = app_planes();
        planes.management = Arc::new(crate::management::ManagementPlane::with_computer_grants(
            Arc::new(Running),
            grants(),
        ));
        if named {
            planes
                .management
                .abilities
                .set_ability_fleet_identity(FleetIdentity::for_test(Names));
        }
        let facts = planes.routes.get(1, 1).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        let mut consent = crate::consent_context(&planes, &facts, &tx, 1, 1);
        consent.carrier = Some(TestCarrier::new(&service));
        let params = approve_settings_fixture_card(
            &service,
            planes.management.apps.computer_grants(),
            &need(app),
            &consent,
            "allow_30m",
        )
        .await;
        let facts = params["facts"].as_array().unwrap();
        let commands: Vec<_> = facts
            .iter()
            .filter(|fact| fact["label"] == "Commands")
            .map(|fact| fact["value"].as_str().unwrap())
            .collect();
        assert_eq!(commands, Vec::from_iter(said), "{app}");
        // The whole-computer choice includes the terminal warning when the
        // app-specific card doesn't.
        let options = params["options"].as_array().unwrap();
        let whole = options
            .iter()
            .find(|option| option["id"] == "computer_30m")
            .unwrap();
        let covers = "Covers every app, including taking over your mouse and keyboard.";
        let expected = if said.is_none() {
            format!("{covers} In a terminal, Cedar can run any command as you.")
        } else {
            covers.to_owned()
        };
        assert_eq!(whole["detail"], expected, "{app}");
    }
}

/// `ComputerGrants::open` gives its store a clock of its own, which must never
/// measure a yes in the running module.
#[test]
fn the_stores_of_the_module_run_on_the_modules_own_clock() {
    let planes = Planes::with_browser_config_journaling(
        Arc::new(crate::HealthState::default()),
        None,
        crate::JournalPersistence::Isolated,
    );
    let own = Arc::as_ptr(planes.lease_clock()).cast::<()>();
    for store in [
        planes.management.agent_grants(),
        planes.management.apps.computer_grants().agent_grants(),
        planes.management.websites.unified_agent_grants().unwrap(),
    ] {
        let clock = store.website_clock().unwrap();
        assert_eq!(Arc::as_ptr(&clock).cast::<()>(), own);
    }
}
