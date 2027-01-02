//! Development-only fixtures for module tests of ability service code.

pub mod ability {
    #[cfg(any(test, ability_fixtures))]
    pub use crate::ability::for_tests::{
        available, eds, outlook, reader, status, stores, unavailable_reason, unit, Availability,
        SourceRead, StatusSource,
    };

    use crate::ability::managed::Abilities;

    #[cfg(any(test, ability_fixtures))]
    pub fn before_grant_commit(abilities: &Abilities) -> Option<&crate::RouteTestHandler> {
        abilities
            .ability_access_fixture
            .before_grant_commit
            .as_ref()
    }

    #[cfg(any(test, ability_fixtures))]
    pub fn set_before_grant_commit(
        abilities: &mut Abilities,
        hold: Option<crate::RouteTestHandler>,
    ) {
        abilities.ability_access_fixture.before_grant_commit = hold;
    }

    pub fn set_invoke_app_command(
        abilities: &mut Abilities,
        adapter: Option<crate::ability_use::host_command::TestAdapter>,
    ) {
        abilities.ability_access_fixture.invoke_app_command = adapter;
    }

    #[cfg(any(test, ability_fixtures))]
    pub fn set_resolve(
        abilities: &mut Abilities,
        resolver: Option<crate::ability::managed::TestResolver>,
    ) {
        abilities.ability_access_fixture.resolve = resolver;
    }

    #[cfg(any(test, ability_fixtures))]
    pub fn set_fail_app_command_spawn(abilities: &mut Abilities, fail: bool) {
        abilities.ability_access_fixture.fail_app_command_spawn = fail;
    }

    #[cfg(any(test, ability_fixtures))]
    pub fn set_serve_changes(abilities: &mut Abilities, serve: bool) {
        abilities.ability_access_fixture.serve_changes = serve;
    }

    #[cfg(all(
        any(test, ability_fixtures),
        notes_reviewed,
        organizer_changes_reviewed
    ))]
    pub fn set_notes_turns(
        abilities: &mut Abilities,
        turns: Option<std::sync::Arc<crate::notes_port::turns::NotesTurns>>,
    ) {
        abilities.ability_access_fixture.notes_turns = turns;
    }

    #[cfg(any(test, ability_fixtures))]
    pub fn set_finish_change(
        abilities: &mut Abilities,
        finish: Option<crate::ability_use::organizer::TestFinish>,
    ) {
        abilities.ability_access_fixture.finish_change = finish;
    }

    #[cfg(any(test, ability_fixtures))]
    pub fn set_before_change_commit(
        abilities: &mut Abilities,
        hold: Option<crate::RouteTestHandler>,
    ) {
        abilities.ability_access_fixture.before_change_commit = hold;
    }

    #[cfg(any(test, ability_fixtures))]
    pub fn set_after_change_commit(
        abilities: &mut Abilities,
        run: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    ) {
        abilities.ability_access_fixture.after_change_commit = run;
    }

    #[cfg(any(test, ability_fixtures))]
    pub fn set_computer(abilities: &mut Abilities, computer: Option<(&'static str, &'static str)>) {
        abilities.ability_access_fixture.computer = computer;
    }

    #[cfg(any(test, ability_fixtures))]
    pub fn set_audit_written(abilities: &mut Abilities, run: Option<Box<dyn Fn() + Send + Sync>>) {
        abilities.ability_access_fixture.audit_written = run;
    }

    #[cfg(any(test, ability_fixtures))]
    pub fn mail_computer_has_initial_id(abilities: &Abilities) -> bool {
        abilities.email_computer.fixture_has_initial_id()
    }

    #[cfg(any(test, ability_fixtures))]
    pub fn set_current_mail_computer(
        abilities: &Abilities,
        current: Option<crate::email_rules::ComputerId>,
    ) {
        abilities.email_computer.fixture_set_current_id(current);
    }

    #[cfg(all(feature = "module-test-support", ability_fixtures))]
    pub fn package_folder(abilities: &mut Abilities, folder: std::path::PathBuf) {
        abilities.set_package_folder_for_test(folder);
    }
}

#[cfg(any(test, ability_fixtures))]
pub mod catalog {
    pub use crate::ability_catalog::for_tests::*;
    use std::sync::Arc;

    use crate::ability_catalog::{copy_store::CopyStore, route::CatalogOpener, Consumer};

    pub mod route {
        pub use crate::ability_catalog::route::for_tests::*;
    }

    pub fn copies(consumer: &mut Consumer, copies: Arc<CopyStore>) {
        consumer.set_copies_for_test(copies);
    }

    pub fn opener(consumer: &mut Consumer, opener: Arc<dyn CatalogOpener>) {
        consumer.set_opener_for_test(opener);
    }
}

#[cfg(any(test, ability_fixtures))]
pub mod mail_watch {
    pub use crate::mail_restrictions::watch::for_tests::{
        connect, open, shared, Dial, Driver, FakeBus,
    };
}

#[cfg(any(test, ability_fixtures))]
pub mod mail_restrictions {
    pub use crate::mail_restrictions::for_tests::*;
}

#[cfg(any(test, ability_fixtures))]
pub mod mail_address {
    pub use crate::mail_address::for_tests::*;

    pub fn clocked_config(
        machine: subc_protocol::MachineId,
        data_home: std::path::PathBuf,
        now: u64,
    ) -> crate::mail_address::source::tool::Config {
        let mut config = crate::mail_address::source::tool::Config::new(machine, data_home);
        config.set_clock(now);
        config
    }
}

#[cfg(any(test, ability_fixtures))]
pub mod ability_helper {
    pub use crate::ability_helper::for_tests::{assert_calls, choice, choice_store, cut, Calls};
    pub use crate::ability_helper::Manager;
}

#[cfg(any(test, ability_fixtures))]
pub mod ability_source {
    pub use crate::ability_source::for_tests::*;
}

#[cfg(any(test, ability_fixtures))]
pub mod ability_use {
    pub use crate::ability_use::for_tests::kept_after_one_action;
    #[cfg(ability_package_host_reviewed)]
    pub use crate::ability_use::OBSERVED_PROGRESS;
    pub use crate::ability_use::{AROUND_AUDIT_ROW, HOST_DECODED_AT};
}

#[cfg(any(app_commands_test_support, mail_reviewed))]
pub mod mail_commands {
    pub use crate::ability_use::host_command::mail::tests::*;

    #[cfg(all(mail_reviewed, any(test, ability_fixtures)))]
    pub fn sample_cards() -> Vec<(&'static str, serde_json::Value)> {
        crate::ability_use::host_command::mail::sample_cards()
    }
}

#[cfg(all(
    notes_reviewed,
    organizer_changes_reviewed,
    any(test, ability_fixtures)
))]
pub mod notes {
    pub use crate::notes_port::turns::for_tests::*;
}

#[cfg(any(test, ability_fixtures))]
pub mod organizer_reply {
    pub use crate::ability_use::organizer::replies::for_tests::*;
}

#[cfg(any(test, ability_fixtures))]
pub mod organizer {
    pub use crate::ability_use::organizer::for_tests::*;
}

#[cfg(all(
    unix,
    photoshop_export_reviewed,
    any(test, ability_fixtures, app_commands_test_support)
))]
pub mod photoshop {
    pub use crate::automation_question::Question;
    pub use crate::photoshop_export::command::{
        clean_up, documents, export, Automation, Dialogs, Ended, Moment, Photoshop, RequestError,
        RequestTime, Surroundings, Why,
    };

    use std::{path::PathBuf, sync::Arc, time::Duration};

    pub fn surroundings(
        temporary: PathBuf,
        home: PathBuf,
        turn: Arc<tokio::sync::Semaphore>,
        time: Duration,
        watch: impl Fn(Moment) + Send + Sync + 'static,
        free_space: impl Fn() -> u64 + Send + Sync + 'static,
    ) -> Surroundings {
        Surroundings {
            temporary,
            home,
            turn,
            dialogs_before: Default::default(),
            time,
            watch: Some(Arc::new(watch)),
            free_space: Some(Arc::new(free_space)),
        }
    }

    pub fn with_time(surroundings: &Surroundings, time: Duration) -> Surroundings {
        Surroundings {
            time,
            ..surroundings.clone()
        }
    }
}

#[cfg(any(test, ability_fixtures))]
tokio::task_local! {
    pub static COMPUTER_CONSENT_PARK_LIMIT_FOR_TEST: std::time::Duration;
}

#[cfg(any(test, ability_fixtures))]
pub use crate::ability_runtime::reply::guest_failed;

#[cfg(any(test, ability_fixtures))]
pub mod runtime {
    pub use crate::ability_runtime::for_tests::*;

    pub fn one_pending_host_call() -> crate::ability_runtime::Progress {
        crate::ability_runtime::Progress {
            host_calls: 1,
            acted: false,
        }
    }
    #[cfg(ability_package_host_reviewed)]
    pub use crate::ability_runtime::test_guest;

    #[cfg(all(
        ability_package_host_reviewed,
        any(
            target_os = "linux",
            target_os = "macos",
            all(windows, windows_agent_browser_reviewed)
        )
    ))]
    pub fn browser_launch_failure(reply: &serde_json::Value) -> crate::ability_runtime::Failure {
        crate::ability_runtime::reply::packaged::Ending::browser_launch(reply).failure
    }

    #[cfg(all(ability_package_host_reviewed, target_os = "macos"))]
    pub fn scripted_computer(
        mut services: crate::ability_runtime::InvocationServices,
        plane: Option<
            std::sync::Arc<cerebellum_desktop::computer_capability::ScriptedComputerPlane>,
        >,
    ) -> crate::ability_runtime::InvocationServices {
        services.set_scripted_computer(plane);
        services
    }

    #[cfg(all(ability_fixtures, ability_package_host_reviewed, target_os = "macos"))]
    pub fn desktop_fixture(
        mut services: crate::ability_runtime::InvocationServices,
        enabled: bool,
    ) -> crate::ability_runtime::InvocationServices {
        services.set_desktop_fixture(enabled);
        services
    }
}
