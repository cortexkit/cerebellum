//! The recorded Photoshop samples, and an isolated host with a pretend
//! Photoshop that they are recorded from.

use std::{fs, path::PathBuf};

use serde_json::Value;

const RECORDINGS: &str = "photoshop-export-v1";

/// Compare a reply with its recorded sample, or write the sample if
/// `CEREBELLUM_PHOTOSHOP_RECORDING_OUTPUT` names a folder.
pub fn recording(name: &str, value: &Value) {
    let bytes = serde_json::to_string_pretty(value).unwrap() + "\n";
    if let Some(output) = std::env::var_os("CEREBELLUM_PHOTOSHOP_RECORDING_OUTPUT") {
        fs::write(PathBuf::from(output).join(name), bytes).unwrap();
    } else {
        let samples = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/vectors")
            .join(RECORDINGS);
        let expected = fs::read_to_string(samples.join(name)).unwrap();
        assert_eq!(expected, bytes, "recording {name}");
    }
}

pub use super::mail_vectors::excludes;

#[test]
fn photoshop_vector_checksums() {
    super::mail_vectors::check_sums(RECORDINGS, None);
}

#[cfg(all(unix, feature = "test-support"))]
pub use host::*;

#[cfg(all(unix, feature = "test-support"))]
mod host {
    use std::{path::Path, sync::Arc};

    use cerebellum_ability::package::{parse_builtin, PHOTOSHOP_EXPORT};
    use subc_protocol::{
        peer::OperatorApp,
        scope::{ScopeAttributes, ScopeKind, ScopeStamp},
        BindIdentity, Principal, RouteTarget,
    };

    use crate::{
        ability::{host_builtin, AbilityPlane, MAIL_DRAFTS},
        ability_grants::{turn_on::AbilityVersion, AbilityGrants, GrantRow, Picks},
        cingulate_client::{desk::ConsentDesk, features::CingulateFeatures, ScriptedCingulate},
        journal::call_records::{CallRecords, InMemoryCallRecordStorage},
        AcceptedBindFacts, HealthState, Planes,
    };

    #[cfg(photoshop_export_reviewed)]
    pub use refused::{refusals, Refused};

    #[cfg(photoshop_export_reviewed)]
    use crate::test_support::pretend_photoshop::Stage;

    pub const AGENT: &str = "fixture-alfonso";
    /// The agent's route.
    pub const CHANNEL: u16 = 51;
    /// The route of the desktop app, which lists and changes permissions.
    pub const DESKTOP: u16 = 52;
    pub const EPOCH: u32 = 1;
    /// The request that a refusal may stop.
    pub const CORR: u64 = 7;

    /// A Mac on which nothing is turned on yet. Mail and Photoshop are
    /// pretended in every build that offers one of them, and a build without
    /// both never gets as far as an app.
    pub struct Fixture {
        pub planes: Planes,
        pub service: Arc<ScriptedCingulate>,
        pub call_file: InMemoryCallRecordStorage,
        #[cfg(photoshop_export_reviewed)]
        stage: Stage,
    }

    impl Fixture {
        /// `person` is an empty folder for the home and the temporary folder.
        /// The first of the `open` documents is the current one.
        #[cfg_attr(not(photoshop_export_reviewed), allow(unused_variables))]
        pub fn new(person: &Path, open: &[(i32, &str)]) -> Self {
            let mut planes = crate::isolated_test_planes(&Arc::new(HealthState::new()));
            let service = ScriptedCingulate::new().accept_execution_reports();
            service.report_features(Some(CingulateFeatures {
                card_picks: true,
                card_presence: true,
                ..Default::default()
            }));
            planes.consent = Arc::new(ConsentDesk::new(Arc::new(service.clone())));
            let call_file = InMemoryCallRecordStorage::new();
            planes.calls = Arc::new(CallRecords::open(
                Box::new(call_file.clone()),
                crate::wall_clock_ms(),
            ));

            let management = Arc::get_mut(&mut planes.management).unwrap();
            management.abilities.abilities = Arc::new(AbilityPlane::for_mail_privacy_test());
            let grants = AbilityGrants::in_memory();
            // A wide Mail permission is only saved once the limits are known.
            grants.enable_unrestricted_mail_fixture(AGENT);
            management.abilities.ability_grants = Some(Arc::new(grants));
            #[cfg(photoshop_export_reviewed)]
            let stage = Stage::new(person, open);
            #[cfg(app_commands_test_support)]
            {
                let apps =
                    cerebellum_ability_service::for_tests::mail_commands::Fake::default().driver();
                #[cfg(photoshop_export_reviewed)]
                let apps = stage.adapter(apps);
                cerebellum_ability_service::for_tests::ability::set_invoke_app_command(
                    &mut management.abilities,
                    Some(apps),
                );
            }
            bind(&planes);
            Self {
                planes,
                service,
                call_file,
                #[cfg(photoshop_export_reviewed)]
                stage,
            }
        }

        /// Save both permissions, as if the person had turned both abilities
        /// on. The rows can also exist in a build that doesn't offer them.
        pub fn turn_on_mail_and_photoshop(&self) {
            for ability in [MAIL_DRAFTS, PHOTOSHOP_EXPORT] {
                let manifest = host_builtin(ability).unwrap().manifest;
                let version = AbilityVersion::from_package(&parse_builtin(manifest).unwrap());
                let grants = self
                    .planes
                    .management
                    .abilities
                    .ability_grants
                    .as_ref()
                    .unwrap();
                let stamp = grants.snapshot(AGENT, ability).unwrap().stamp;
                let row = GrantRow {
                    agent_id: AGENT.into(),
                    ability: version.ability,
                    reach: version.reach,
                    reach_digest: version.reach_digest,
                    acts_allowed: version.acts,
                    picks: Picks {
                        apps: vec![],
                        sites: vec![],
                        stores: Default::default(),
                    },
                    granted_at_ms: 1,
                    machine_uuid: None,
                };
                grants.compare_and_write(row, stamp).unwrap().unwrap();
            }
        }
    }

    fn bind(planes: &Planes) {
        let prefrontal = Principal::Reserved {
            module_id: "prefrontal".into(),
        };
        let mut agent = AcceptedBindFacts::from_bind(
            &BindIdentity::new("ability-use-fixture", "session"),
            Some(prefrontal.clone()),
            None,
            None,
            &RouteTarget::ToolProvider {
                module_id: "cerebellum".into(),
            },
        )
        .with_scope(Some(
            ScopeStamp::new(prefrontal, "ability-head", 1, ScopeKind::Head)
                .with_owner_authorized(true)
                .with_attributes(
                    ScopeAttributes::new()
                        .with_delegates(true)
                        .with_agent_id(Some(AGENT.into())),
                ),
        ));
        agent.effective_capability_scope =
            Some(vec![crate::flat_tools::ABILITY_USE_CAPABILITY.into()]);
        planes.routes.insert(CHANNEL, EPOCH, agent);

        let mut desktop = AcceptedBindFacts::from_bind(
            &BindIdentity::new("fixture", "settings"),
            Some(Principal::Direct),
            None,
            None,
            &RouteTarget::ManagementSurface {
                module_id: "cerebellum".into(),
            },
        );
        desktop.operator_app = Some(OperatorApp::new("alfonso-desktop", 42));
        planes.routes.insert(DESKTOP, EPOCH, desktop);
    }

    #[cfg(photoshop_export_reviewed)]
    mod refused {
        use std::{fs, path::Path, sync::atomic::Ordering, time::Duration};

        use serde_json::{json, Value};

        use super::*;
        use crate::test_support::pretend_photoshop::{Act, App, Sent};
        use cerebellum_ability_service::for_tests::photoshop::{Automation, Ended, Moment, Why};

        impl Fixture {
            /// The next export crashes after it has committed.
            pub fn lose_the_export_after_it_committed(&self) {
                self.crash_at(Moment::Marked);
            }

            /// Stop the next export after it has committed against a stop. The
            /// host then answers without waiting for it.
            pub fn stop_the_export_after_its_gate(&self) {
                let planes = self.planes.clone();
                self.stage.watch(move |now| {
                    if now == Moment::GateTaken {
                        stop(&planes);
                    }
                });
            }

            fn crash_at(&self, moment: Moment) {
                self.stage
                    .watch(move |now| assert_ne!(now, moment, "the file work is lost"));
            }

            fn app(&self) -> &App {
                &self.stage.app
            }

            fn no_copy(&self, why: Why) {
                *self.app().not_found.lock().unwrap() = Some(why);
            }

            fn spoil(&self, spoil: fn(&Path)) {
                *self.app().spoil.lock().unwrap() = Some(spoil);
            }

            /// Photoshop shows the second document.
            fn another_in_front(&self) {
                let app = self.app();
                let second = app.open.lock().unwrap()[1].0;
                app.click_on(second);
            }

            fn fail_the_export(&self, why: Why) {
                self.app().on_request(move |sent| match sent {
                    Sent::Export(..) => Act::Fail(why, Ended::Replied),
                    _ => Act::Answer,
                });
            }

            /// Fail every request with an answer from Photoshop.
            fn refuse(&self, why: Why) {
                self.app()
                    .on_request(move |_| Act::Fail(why, Ended::Replied));
            }
        }

        fn stop(planes: &Planes) {
            let call = planes.cancellations.get((CHANNEL, EPOCH, CORR));
            call.unwrap().cancel();
        }

        /// The refusals that are about the document in front inside Photoshop.
        type Arrange = fn(&Fixture);
        const FRONT: [(&str, Arrange); 6] = [
            ("photoshop_in_use", |f| {
                f.another_in_front();
                f.app().in_front.store(true, Ordering::SeqCst);
            }),
            ("document_not_in_front", |f| {
                f.fail_the_export(Why::NotInFront);
            }),
            ("photoshop_window_closed", |f| {
                f.fail_the_export(Why::WindowClosed);
            }),
            ("photoshop_failed", |f| {
                f.fail_the_export(Why::NotAvailable(8800));
            }),
            ("export_invalid", |f| f.fail_the_export(Why::NoFolder(-120))),
            // Photoshop shows a window after the document has changed.
            ("expired", |f| {
                f.another_in_front();
                f.stage.give(Duration::from_secs(1));
                f.app().on_request(|sent| match sent {
                    Sent::Export(..) => Act::Window,
                    _ => Act::Answer,
                });
            }),
        ];

        /// One call that is refused with `outcome`.
        pub struct Refused {
            pub action: &'static str,
            pub input: Value,
            pub outcome: &'static str,
            prepare: fn(&Fixture),
        }

        impl Refused {
            /// Make the next call on `f` end this way.
            pub fn prepare(&self, f: &Fixture) {
                (self.prepare)(f);
            }
        }

        /// Every refusal of the two commands. `document` is open, and `closed`
        /// is a number that isn't.
        pub fn refusals(document: i32, closed: i32, requested_name: &str) -> Vec<Refused> {
            let export = json!({"document": document, "format": "png"});
            let named = json!({"document": document, "format": "png", "name": requested_name});
            let mut cases = Vec::new();
            let mut add = |action, input: &Value, outcome, prepare: fn(&Fixture)| {
                cases.push(Refused {
                    action,
                    input: input.clone(),
                    outcome,
                    prepare,
                });
            };
            for (action, input) in [("documents", &json!({})), ("export", &export)] {
                let mut add = |outcome, prepare: fn(&Fixture)| add(action, input, outcome, prepare);
                add("photoshop_not_running", |f| f.no_copy(Why::NotRunning));
                add("photoshop_several_copies", |f| {
                    f.no_copy(Why::SeveralCopies)
                });
                add("photoshop_identity_refused", |f| {
                    f.no_copy(Why::IdentityRefused);
                });
                add("photoshop_restarted", |f| f.refuse(Why::Restarted));
                add("photoshop_busy", |f| f.refuse(Why::Busy));
                add("expired", |f| f.stage.give(Duration::ZERO));
                add("photoshop_failed", |f| f.refuse(Why::Failed(Some(-50))));
                add("photoshop_failed", |f| f.refuse(Why::Failed(None)));
                add("automation_permission_required", |f| {
                    f.app().says([Automation::Refused]);
                });
                add("cancelled", |f| {
                    let planes = f.planes.clone();
                    f.app().on_request(move |_| {
                        stop(&planes);
                        Act::Answer
                    });
                });
                add("withdrawn", |f| {
                    let planes = f.planes.clone();
                    f.app().on_request(move |_| {
                        let grants = planes.management.abilities.ability_grants.as_ref().unwrap();
                        let revoked = grants.revoke(AGENT, PHOTOSHOP_EXPORT);
                        revoked.unwrap().unwrap();
                        Act::Answer
                    });
                });
            }
            for (outcome, prepare) in FRONT {
                add("export", &export, outcome, prepare);
            }
            let not_open = json!({"document": closed, "format": "png"});
            add("export", &not_open, "document_not_open", |_| {});
            let slash = json!({
                "document": document, "format": "png", "name": format!("{requested_name}/"),
            });
            add("export", &slash, "ability_input_invalid", |_| {});
            let mut add = |outcome, prepare: fn(&Fixture)| add("export", &named, outcome, prepare);
            add("export_waiting", |f| {
                f.stage.turn.forget_permits(1);
                f.stage.give(Duration::from_millis(100));
            });
            add("export_several_files", |f| {
                f.spoil(|folder| fs::write(folder.join("export-2.png"), "a slice").unwrap());
            });
            add("export_too_large", |f| {
                f.spoil(|folder| {
                    let picture = fs::File::create(folder.join("export.png")).unwrap();
                    picture.set_len(200 * 1024 * 1024 + 1).unwrap();
                });
            });
            add("export_invalid", |f| {
                f.spoil(|folder| fs::write(folder.join("export.png"), "no picture").unwrap());
            });
            add("export_names_taken", |f| {
                f.stage.watch({
                    let alfonso = f.stage.alfonso();
                    move |now| {
                        if let Moment::Renaming(name) = now {
                            fs::write(alfonso.join(name), "an older picture").unwrap();
                        }
                    }
                });
            });
            add("picture_not_saved", |f| {
                fs::write(f.stage.alfonso(), "a file, not a folder").unwrap();
            });
            add("internal_error", |f| f.crash_at(Moment::Staged));
            cases
        }
    }
}
