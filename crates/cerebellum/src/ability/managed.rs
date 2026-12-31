//! Ability and email permission state used by management operations.

use std::sync::{Arc, OnceLock};

use cerebellum_permissions::ability_grants::card_text::FleetIdentity;

pub struct Abilities {
    pub(crate) abilities: Arc<crate::ability::AbilityPlane>,
    pub(crate) ability_grants: Option<Arc<crate::ability_grants::AbilityGrants>>,
    pub(crate) email_rules: Arc<crate::email_rules::Store>,
    pub(crate) email_computer: Arc<MailComputer>,
    #[cfg(feature = "test-support")]
    pub(crate) ability_package_folder: Option<std::path::PathBuf>,
    pub(crate) ability_fleet_identity: Arc<OnceLock<Arc<FleetIdentity>>>,
    #[cfg(any(test, app_commands_test_support))]
    pub(crate) ability_access_fixture: crate::management_dispatch::ability_access::Fixtures,
}

/// Share the installed reader with jobs that can finish after the inbound call.
#[derive(Default)]
pub(crate) struct MailComputer {
    pub(crate) reader: OnceLock<crate::email_rules::ComputerReader>,
    #[cfg(any(test, app_commands_test_support))]
    #[cfg_attr(
        not(mail_reviewed),
        allow(
            dead_code,
            reason = "the fixture is consumed only by reviewed Mail commands"
        )
    )]
    pub(crate) fixture: ComputerFixture,
}

/// The id of this computer in a test, in place of what Connected Devices says.
#[cfg(any(test, app_commands_test_support))]
#[cfg_attr(
    not(mail_reviewed),
    allow(
        dead_code,
        reason = "the fixture is consumed only by reviewed Mail commands"
    )
)]
#[derive(Default)]
pub(crate) struct ComputerFixture {
    pub(crate) self_id: Option<crate::email_rules::ComputerId>,
    /// What it is from now on, in place of `self_id`.
    #[cfg(test)]
    pub(crate) self_now: std::sync::Mutex<Option<Option<crate::email_rules::ComputerId>>>,
}

#[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
impl MailComputer {
    pub(crate) async fn read(
        &self,
    ) -> Result<crate::email_rules::ComputerId, crate::email_rules::ComputerUnavailable> {
        #[cfg(test)]
        if let Some(now) = &*self.fixture.self_now.lock().unwrap() {
            return now.clone().ok_or(crate::email_rules::ComputerUnavailable);
        }
        #[cfg(any(test, app_commands_test_support))]
        if let Some(id) = &self.fixture.self_id {
            return Ok(id.clone());
        }
        crate::email_rules::computer_self_on(&self.reader).await
    }
}

impl Abilities {
    #[cfg(test)]
    pub(crate) fn reader_mut(&mut self) -> &mut crate::ability::AbilityPlane {
        Arc::get_mut(&mut self.abilities).expect("install the fixture before sharing the reader")
    }

    pub(crate) fn read_offers(&self) -> crate::ability_catalog::reconcile::resolve::ReadOffers<'_> {
        let offers = crate::ability_catalog::reconcile::resolve::ReadOffers::new(
            self.abilities.offered(),
            self.abilities.platform,
        );
        #[cfg(test)]
        let offers = offers.with_fixture(self.ability_access_fixture.resolve.as_deref());
        #[cfg(feature = "test-support")]
        let offers = offers.with_folder(self.ability_package_folder.as_deref());
        offers
    }
    #[cfg(any(test, app_commands_test_support))]
    #[cfg_attr(
        not(mail_reviewed),
        allow(
            dead_code,
            reason = "only reviewed Mail command tests install the fixture"
        )
    )]
    pub(crate) fn set_mail_computer_fixture(&mut self, id: Option<crate::email_rules::ComputerId>) {
        Arc::get_mut(&mut self.email_computer)
            .expect("install the fixture before sharing the reader")
            .fixture
            .self_id = id;
    }

    /// Publish the daemon-backed identity source after the plane is shared.
    pub(crate) fn set_ability_fleet_identity(&self, identity: FleetIdentity) {
        let _ = self.ability_fleet_identity.set(Arc::new(identity));
    }

    pub(crate) fn ability_fleet_identity(&self) -> Option<&Arc<FleetIdentity>> {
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
