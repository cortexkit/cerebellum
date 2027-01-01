//! Ability and email permission state used by management operations.

use std::sync::{Arc, OnceLock};

use cerebellum_permissions::ability_grants::card_text::FleetIdentity;

#[cfg(any(test, ability_fixtures, app_commands_test_support))]
mod fixtures;
#[cfg(any(test, ability_fixtures, app_commands_test_support))]
pub(crate) use fixtures::Fixtures;
#[cfg(any(test, ability_fixtures))]
pub(crate) use fixtures::TestResolver;

pub struct Abilities {
    pub abilities: Arc<crate::ability::AbilityPlane>,
    pub ability_grants: Option<Arc<crate::ability_grants::AbilityGrants>>,
    pub email_rules: Arc<crate::email_rules::Store>,
    pub email_computer: Arc<MailComputer>,
    #[cfg(feature = "module-test-support")]
    ability_package_folder: Option<std::path::PathBuf>,
    pub ability_fleet_identity: Arc<OnceLock<Arc<FleetIdentity>>>,
    #[cfg(any(test, ability_fixtures, app_commands_test_support))]
    pub(crate) ability_access_fixture: Fixtures,
}

/// Share the installed reader with jobs that can finish after the inbound call.
#[derive(Default)]
pub struct MailComputer {
    pub reader: OnceLock<crate::email_rules::ComputerReader>,
    #[cfg(any(test, ability_fixtures, app_commands_test_support))]
    #[cfg_attr(
        not(mail_reviewed),
        allow(
            dead_code,
            reason = "the fixture is consumed only by reviewed Mail commands"
        )
    )]
    fixture: ComputerFixture,
}

/// The id of this computer in a test, in place of what Connected Devices says.
#[cfg(any(test, ability_fixtures, app_commands_test_support))]
#[cfg_attr(
    not(mail_reviewed),
    allow(
        dead_code,
        reason = "the fixture is consumed only by reviewed Mail commands"
    )
)]
#[derive(Default)]
struct ComputerFixture {
    self_id: Option<crate::email_rules::ComputerId>,
    /// What it is from now on, in place of `self_id`.
    #[cfg(any(test, ability_fixtures))]
    self_now: std::sync::Mutex<Option<Option<crate::email_rules::ComputerId>>>,
}

#[cfg(any(test, ability_fixtures))]
impl MailComputer {
    pub(crate) fn fixture_has_initial_id(&self) -> bool {
        self.fixture.self_id.is_some()
    }

    pub(crate) fn fixture_set_current_id(&self, current: Option<crate::email_rules::ComputerId>) {
        *self.fixture.self_now.lock().unwrap() = Some(current);
    }
}

#[cfg(any(mail_command_worker, all(any(test, ability_fixtures), mail_reviewed)))]
impl MailComputer {
    pub async fn read(
        &self,
    ) -> Result<crate::email_rules::ComputerId, crate::email_rules::ComputerUnavailable> {
        #[cfg(any(test, ability_fixtures))]
        if let Some(now) = &*self.fixture.self_now.lock().unwrap() {
            return now.clone().ok_or(crate::email_rules::ComputerUnavailable);
        }
        #[cfg(any(test, ability_fixtures, app_commands_test_support))]
        if let Some(id) = &self.fixture.self_id {
            return Ok(id.clone());
        }
        crate::email_rules::computer_self_on(&self.reader).await
    }
}

impl Abilities {
    pub fn new(ability_grants: Option<Arc<crate::ability_grants::AbilityGrants>>) -> Self {
        #[cfg(ability_fixtures)]
        std::hint::black_box(crate::FIXTURES_MARKER);
        Self {
            abilities: Arc::default(),
            ability_grants,
            email_rules: Arc::default(),
            email_computer: Arc::default(),
            #[cfg(feature = "module-test-support")]
            ability_package_folder: None,
            ability_fleet_identity: Arc::default(),
            #[cfg(any(test, ability_fixtures, app_commands_test_support))]
            ability_access_fixture: Fixtures::default(),
        }
    }

    #[cfg(all(feature = "module-test-support", ability_fixtures))]
    pub(crate) fn set_package_folder_for_test(&mut self, folder: std::path::PathBuf) {
        self.ability_package_folder = Some(folder);
    }

    #[cfg(any(test, ability_fixtures))]
    pub fn reader_mut(&mut self) -> &mut crate::ability::AbilityPlane {
        Arc::get_mut(&mut self.abilities).expect("install the fixture before sharing the reader")
    }

    pub fn read_offers(&self) -> crate::ability_catalog::reconcile::resolve::ReadOffers<'_> {
        let offers = crate::ability_catalog::reconcile::resolve::ReadOffers::new(
            self.abilities.offered(),
            self.abilities.platform,
        );
        #[cfg(any(test, ability_fixtures))]
        let offers = offers.with_fixture(self.ability_access_fixture.resolve.as_deref());
        #[cfg(feature = "module-test-support")]
        let offers = offers.with_folder(self.ability_package_folder.as_deref());
        offers
    }
    #[cfg(any(test, ability_fixtures, app_commands_test_support))]
    #[cfg_attr(
        not(mail_reviewed),
        allow(
            dead_code,
            reason = "only reviewed Mail command tests install the fixture"
        )
    )]
    pub fn set_mail_computer_fixture(&mut self, id: Option<crate::email_rules::ComputerId>) {
        Arc::get_mut(&mut self.email_computer)
            .expect("install the fixture before sharing the reader")
            .fixture
            .self_id = id;
    }

    /// Publish the daemon-backed identity source after the plane is shared.
    pub fn set_ability_fleet_identity(&self, identity: FleetIdentity) {
        let _ = self.ability_fleet_identity.set(Arc::new(identity));
    }

    pub fn ability_fleet_identity(&self) -> Option<&Arc<FleetIdentity>> {
        self.ability_fleet_identity.get()
    }
}

#[cfg(all(test, mail_reviewed))]
mod tests {
    use super::*;
    use crate::email_rules::ComputerId;

    #[tokio::test]
    async fn a_shared_mail_reader_prefers_the_current_reading_even_when_unavailable() {
        let id = |c: &str| ComputerId::from_connected_devices_self(c.repeat(32)).unwrap();
        let mut reader = MailComputer::default();
        reader.fixture.self_id = Some(id("1"));
        let reader = Arc::new(reader);
        let outstanding_job = Arc::clone(&reader);

        assert_eq!(outstanding_job.read().await.unwrap(), id("1"));
        *reader.fixture.self_now.lock().unwrap() = Some(Some(id("2")));
        assert_eq!(outstanding_job.read().await.unwrap(), id("2"));
        *reader.fixture.self_now.lock().unwrap() = Some(None);
        assert!(outstanding_job.read().await.is_err());
    }
}
