pub(super) use cerebellum_desktop::for_tests::app_use::LiveAppUse;

mod serve_tests {
    use super::*;
    use crate::computer_capability::{
        servable, AppUseSettings, ComputerPlane, ResultSchemaEnforcement, ServeContext,
    };
    use cerebellum_computer::capture::InMemoryCaptureBackend;
    use cerebellum_computer::platform::TargetResolution;
    use cerebellum_core::clock::FakeClock;
    use cerebellum_core::config::AppUse;
    use cerebellum_core::journal::JournalIdentity;
    use cerebellum_desktop::for_tests::permissions;
    use cerebellum_desktop::for_tests::root::{
        app_use_on_plane, app_use_seen, ComputerPlaneFixture,
    };
    use serde_json::{json, Value};
    use std::sync::Arc;

    type Plane = ComputerPlane<InMemoryCaptureBackend>;

    struct MissingTarget;

    impl crate::computer_capability::apps::TargetResolver for MissingTarget {
        fn resolve(&self, _bundle_identity: &str) -> TargetResolution {
            TargetResolution::NotRunning
        }
    }

    fn plane(live: LiveAppUse) -> Plane {
        ComputerPlane::with_result_schema_enforcement(ResultSchemaEnforcement::DetectOnly)
            .with_permission_liveness(permissions::live_for_test())
            .with_app_use(live)
    }

    #[test]
    fn a_plane_from_any_constructor_defaults_to_background() {
        let planes: [Plane; 3] = [
            ComputerPlane::new(),
            ComputerPlane::with_result_schema_enforcement(ResultSchemaEnforcement::Withhold),
            ComputerPlane::with_synthetic_driver(
                cerebellum_computer::platform::UnsupportedPlatformDriver::new,
            ),
        ];
        for plane in planes {
            assert_eq!(
                app_use_on_plane(&plane).settings_for_call(),
                AppUseSettings::default()
            );
        }
    }

    fn identity() -> JournalIdentity {
        JournalIdentity {
            witness: cerebellum_core::dispatch_witness::DispatchWitness::detached(),
            principal: "prefrontal".into(),
            conversation_key: "conversation-1".into(),
            agent_project_id: "project-1".into(),
            session_kind: cerebellum_core::identity::SessionKind::Primary,
            origin: Default::default(),
            computer_order: None,
        }
    }

    async fn serve(
        plane: &Plane,
        management: &Arc<crate::management::ManagementPlane>,
        capability_id: &str,
        arguments: Value,
    ) -> Value {
        let clock = FakeClock::new();
        plane
            .serve(
                servable(capability_id).unwrap(),
                &arguments,
                ServeContext {
                    cancel: cerebellum_permissions::cancel_handle::CancelHandle::for_uninterruptible_probe(),
                    grantee: "project-1",
                    identity: identity(),
                    apps: &management.apps,
                    consent: cerebellum_permissions::computer_grants::ConsentContext::without_carrier(
                        cerebellum_permissions::computer_grants::GrantCaller::new(
                            "conversation-1".into(),
                            "project-1".into(),
                            false,
                        ),
                    ),
                    clock: &clock,
                    now_ms: 10,
                },
                |_| InMemoryCaptureBackend::default(),
            )
            .await
            .expect("detect-only serving returns every reply")
    }

    fn management() -> Arc<crate::management::ManagementPlane> {
        Arc::new(crate::management::ManagementPlane::new(Arc::new(
            MissingTarget,
        )))
    }

    fn wait_arguments() -> Value {
        json!({
            "app": "com.example.Editor",
            "predicate": "element_enabled_is true Role:Title=AXButton:Save",
            "timeout_ms": 0,
        })
    }

    #[tokio::test]
    async fn an_unapproved_foreground_setting_reaches_serve_only_as_background() {
        let live = LiveAppUse::default();
        live.apply(AppUseSettings {
            app_use: AppUse::Foreground,
            approved: false,
        });
        let plane = plane(live);
        let management = management();
        let note = crate::computer_capability::picture_slot::APP_USE_NOTE
            .scope(std::cell::RefCell::new(None), async {
                serve(&plane, &management, "computer.wait", wait_arguments()).await;
                crate::computer_capability::picture_slot::APP_USE_NOTE
                    .with(|note| note.borrow().clone())
                    .unwrap()
            })
            .await;
        assert_eq!(app_use_seen(&plane), [Some(AppUse::Background)]);
        assert!(
            note.contains("unsupported"),
            "a call without a daemon carrier explains the fallback"
        );
    }

    #[tokio::test]
    async fn managed_updates_reach_the_next_call_without_a_restart() {
        let plane = plane(LiveAppUse::default());
        let management = management();

        serve(&plane, &management, "computer.wait", wait_arguments()).await;
        for app_use in [AppUse::Foreground, AppUse::Background] {
            app_use_on_plane(&plane).apply(AppUseSettings {
                app_use,
                approved: true,
            });
            serve(&plane, &management, "computer.wait", wait_arguments()).await;
        }
        assert_eq!(
            app_use_seen(&plane),
            [
                Some(AppUse::Background),
                Some(AppUse::Foreground),
                Some(AppUse::Background)
            ]
        );
    }

    #[tokio::test]
    async fn live_delivery_does_not_change_the_restart_only_cursor_setting() {
        use subc_protocol::config::{ConfigStatus, ConfigView};

        let (cursor, mut lines) = crate::computer_capability::cursor::Coordinator::channel();
        let plane = plane(LiveAppUse::default()).with_cursor(cursor);
        let management = management();
        let view = ConfigView::new(
            0,
            json!({"computer_use":{"agent_cursor":false,"app_use":"foreground"}}),
            Default::default(),
            vec![],
            ConfigStatus::Active,
        );
        app_use_on_plane(&plane).apply(
            crate::settings::config_apply(&view)
                .unwrap()
                .app_use_settings(),
        );
        serve(&plane, &management, "computer.wait", wait_arguments()).await;
        assert_eq!(app_use_seen(&plane).as_slice(), [Some(AppUse::Foreground)]);
        // Turning the cursor off sends its transport a wake line; none came.
        assert!(lines.try_recv().is_err());
    }
}
use cerebellum_desktop::for_tests::app_use::LiveAppUseFixture;
