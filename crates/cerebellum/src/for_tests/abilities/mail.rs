//! Start the module against a test daemon without installing native Mail or desktop services.

use crate::{ModuleConfig, ModuleError, Planes};
use cerebellum_ability_service::{
    ability::AbilityPlane,
    ability_catalog::route::{DaemonCatalog, MailOpener},
    mail_restrictions::watch::Bus,
};
use cerebellum_permissions::{
    ability_grants::AbilityGrants,
    cingulate_client::{desk::ConsentDesk, ScriptedCingulate},
    shared_bus::SharedBus,
};
use std::{path::PathBuf, sync::Arc};

pub mod assigned;
#[cfg(all(any_app_commands_reviewed, any(test, mail_reviewed)))]
pub mod commands;

pub fn supervised_open_body() -> Vec<u8> {
    crate::module_runtime::ability_catalog_route::supervised_open_body()
}

pub fn catalog_for_connection(path: PathBuf, module: String) -> DaemonCatalog {
    crate::module_runtime::ability_catalog_route::for_connection_file(path, module)
}

pub enum ModuleEnding {
    Disconnected(Result<(), ModuleError>),
    #[cfg(unix)]
    Terminated,
}

#[cfg(mail_reviewed)]
pub fn planes_with_records(store: Arc<AbilityGrants>, path: PathBuf) -> Planes {
    Planes::with_mail_records_at_for_test(store, path)
}

#[cfg(mail_reviewed)]
pub fn records_opened(planes: &Planes) -> bool {
    planes.calls.opened_without_error()
}

pub async fn startup<B: Bus + Send + Sync + 'static>(
    path: PathBuf,
    bus: SharedBus<B>,
    opener: Arc<dyn MailOpener>,
    store: Arc<AbilityGrants>,
    reader: AbilityPlane,
) -> ModuleEnding {
    let config = ModuleConfig {
        connection_file_path: path,
        module_id: "cerebellum".into(),
        health: Default::default(),
        agent_cursor: false,
        browser: Default::default(),
    };
    let registry = crate::module_runtime::RegistryInputs::for_test(bus, opener);
    let prepare = move |planes: &mut Planes| {
        // The isolated journal belongs to this connection, not the operator's store.
        store
            .mail_call_records_opened(planes.calls.opened_without_error())
            .unwrap();
        let mut management = crate::management::ManagementPlane::new(Arc::new(
            crate::computer_capability::apps::PlatformResolver::new(),
        ));
        management.abilities.ability_grants = Some(store);
        management.abilities.abilities = Arc::new(reader);
        planes.management = Arc::new(management);
        let desk = ScriptedCingulate::new().accept_execution_reports();
        planes.consent = Arc::new(ConsentDesk::new(Arc::new(desk)));
        #[cfg(module_fixtures)]
        {
            planes.desktop_fixture = true;
        }
    };
    match crate::module_runtime::run(config, prepare, None, None, Some(registry)).await {
        crate::ModuleEnding::Disconnected(result) => ModuleEnding::Disconnected(result),
        #[cfg(unix)]
        crate::ModuleEnding::Terminated => ModuleEnding::Terminated,
    }
}
