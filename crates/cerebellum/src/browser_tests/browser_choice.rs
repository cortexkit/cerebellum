use crate::browser_choice::*;
use crate::Planes;
use crate::{
    browser_session::BROWSER_LAUNCH, control_flags, flat_tools,
    handle_tool_request_for_test_with_planes, manifest, send_hello, settings,
    tool_dispatch::handle_browser_control, Frame, FrameType, HealthConfig, HealthState,
    ModuleConfig,
};
use crate::{BrowserSurface, JournalPersistence};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use subc_client_rs::config::{
    ConfigStatus, ConfigView, Layer, LayerValue, Schema, ValidationContext,
};
use tokio::sync::mpsc;

fn settings_view(values: Value) -> ConfigView {
    let declaration =
        settings::config_declaration(Path::new("/fixtures/cerebellum.jsonc")).unwrap();
    let tuple = Schema::new(declaration.schema)
        .unwrap()
        .review_tuple(
            &[LayerValue::new(Layer::User, values)],
            &ValidationContext::new("cerebellum", None),
        )
        .unwrap();
    ConfigView::new(
        0,
        tuple.effective,
        tuple.sources,
        vec![],
        ConfigStatus::Active,
    )
}

fn planes(choice: BrowserChoice, real_module: bool) -> Planes {
    planes_with_settings(
        BrowserSettings {
            choice,
            ..BrowserSettings::default()
        },
        real_module,
    )
}

fn planes_with_settings(browser: BrowserSettings, real_module: bool) -> Planes {
    let mut input = PlaneInputs::new(browser, real_module);
    cerebellum_browser::for_tests::set_hooks(&mut input, ConstructionHooks::default());
    Planes::with_browser_state_impl(
        Arc::new(HealthState::new()),
        JournalPersistence::Isolated,
        None,
        None,
        input,
    )
}

async fn hello(planes: &Planes, fixture: BrowserSurface) -> Value {
    let (writer, mut frames) = mpsc::channel(1);
    let config = ModuleConfig {
        connection_file_path: Default::default(),
        module_id: "cerebellum".into(),
        health: HealthConfig::default(),
        agent_cursor: false,
        browser: BrowserSettings {
            choice: BrowserChoice::Explicit(fixture),
            ..BrowserSettings::default()
        },
    };
    send_hello(&writer, &config, planes.runtime_browser.is_some(), false)
        .await
        .unwrap();
    let frame = frames.try_recv().unwrap();
    assert_eq!(frame.header.ty, FrameType::Hello);
    serde_json::from_slice::<Value>(&frame.body).unwrap()["manifest"].clone()
}

async fn request(planes: &Planes, name: &str, arguments: Value) -> (FrameType, Value) {
    let frame = Frame::build(
        FrameType::Request,
        control_flags(),
        4,
        1,
        1,
        serde_json::to_vec(&json!({"name":name,"arguments":arguments})).unwrap(),
    )
    .unwrap();
    let (writer, mut replies) = mpsc::channel(8);
    handle_tool_request_for_test_with_planes(frame, &writer, planes)
        .await
        .unwrap();
    let reply = replies.try_recv().unwrap();
    (
        reply.header.ty,
        serde_json::from_slice(&reply.body).unwrap(),
    )
}

fn not_configured_reply() -> Value {
    json!({
        "outcome":"executable_missing",
        "reason":"Fonso browser is off. To turn it on, set Fonso browser to Automatic in Settings, then restart Browser and Computer Use with `ck module restart cerebellum`.",
    })
}

fn unsupported_launch_reply() -> Value {
    json!({
        "outcome": "browser_launch_unsupported",
        "reason": "this build has no browser launcher for this platform",
        "platform": std::env::consts::OS,
    })
}

async fn assert_served(planes: &Planes, hello: &Value, supported: bool, user_supported: bool) {
    let has_browser_use = |tools: &Value| {
        tools
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == flat_tools::BROWSER_USE)
    };
    assert_eq!(has_browser_use(&hello["provides"][0]["tools"]), supported);
    let (kind, catalog) = request(planes, "tool.catalog", json!({})).await;
    assert_eq!(kind, FrameType::Response, "{catalog}");
    assert_eq!(has_browser_use(&catalog["tools"]), supported);

    let (_, own) = request(planes, flat_tools::BROWSER_USE, json!({"action":"status"})).await;
    let (kind, user) = request(
        planes,
        flat_tools::BROWSER_USE,
        json!({"action":"status","browser":"user"}),
    )
    .await;
    if supported {
        assert_eq!(own["outcome"], "no_session", "{own}");
    } else {
        assert_eq!(own["code"], "tool_disabled", "{own}");
    }
    if user_supported {
        assert_eq!(kind, FrameType::Response, "{user}");
        assert_eq!(
            user,
            json!({"browser":"user", "outcome":"ok", "connected":false, "tabs":[]})
        );
    } else if supported {
        assert_eq!(kind, FrameType::Error, "{user}");
        assert_eq!(user["browser"], "user", "{user}");
        assert_eq!(user["code"], "user_browser_not_supported", "{user}");
    } else {
        assert_eq!(kind, FrameType::Error, "{user}");
        assert_eq!(user["code"], "tool_disabled", "{user}");
    }
}

#[tokio::test]
async fn real_module_advertises_the_build_not_the_choice() {
    let supported = cfg!(any(target_os = "macos", target_os = "linux"))
        || (cfg!(all(windows, windows_agent_browser_reviewed))
            && option_env!("CEREBELLUM_WINDOWS_AGENT_BROWSER_REVIEW_REVISION")
                .is_some_and(|revision| !revision.trim().is_empty()));
    #[cfg(not(windows))]
    let user_supported = supported;
    #[cfg(windows)]
    let (supported, user_supported) = match std::env::var("EXPECT_CHROME_TOOL_ADMISSION").as_deref()
    {
        Ok("disabled") => (false, false),
        Ok("agent-only") => (true, false),
        Ok("both") => (true, true),
        Err(std::env::VarError::NotPresent) => (
            supported,
            supported
                && cerebellum_bridge_protocol::bridge_enabled(option_env!(
                    "CEREBELLUM_WINDOWS_USER_BROWSER_REVIEW_REVISION"
                )),
        ),
        other => {
            panic!("expected EXPECT_CHROME_TOOL_ADMISSION=both|agent-only|disabled, got {other:?}")
        }
    };
    let view = settings_view(json!({}));
    let disabled = planes_with_settings(
        settings::StartupSettings::from_view(&view).unwrap().browser,
        true,
    );
    assert_eq!(disabled.browser_choice, BrowserChoice::Disabled);
    assert_eq!(
        disabled.runtime_browser,
        Some(BrowserSurface::NotConfigured)
    );
    assert!(disabled.browser_config.is_none());
    assert!(disabled.launch_service.is_none());
    let disabled_hello = hello(&disabled, BrowserSurface::NotConfigured).await;
    assert_served(&disabled, &disabled_hello, supported, user_supported).await;
    if supported {
        let (_, reply) = request(
            &disabled,
            flat_tools::BROWSER_USE,
            json!({"action":"launch"}),
        )
        .await;
        assert_eq!(reply, not_configured_reply());
    }

    let view = settings_view(json!({"browser":{"mode":"automatic"}}));
    let automatic = planes_with_settings(
        settings::StartupSettings::from_view(&view).unwrap().browser,
        true,
    );
    assert_eq!(
        automatic.browser_choice,
        BrowserChoice::Automatic {
            product: BrowserProduct::ChromeStable
        }
    );
    let config = automatic.browser_config.as_ref().unwrap();
    assert_eq!(config.executable_path, None);
    assert_eq!(config.expected_identity, None);
    assert_eq!(
        automatic.runtime_browser,
        Some(BrowserSurface::Available(config.clone()))
    );
    assert_eq!(automatic.launch_service.is_some(), supported);
    // The fixed limits reach the engine; the idle timeout is the delivered
    // setting.
    let fixed = BrowserTiming::default().into_pathless_config();
    assert_eq!(
        config.launch_handshake_deadline_ms,
        fixed.launch_handshake_deadline_ms
    );
    assert_eq!(
        config.termination_grace_period_ms,
        fixed.termination_grace_period_ms
    );
    assert_eq!(
        config.browser_exit_observation_deadline_ms,
        fixed.browser_exit_observation_deadline_ms
    );
    assert_eq!(
        config.navigation_settle_deadline_ms,
        fixed.navigation_settle_deadline_ms
    );
    assert_eq!(
        view.effective["browser"]["browser_idle_timeout_minutes"]
            .as_u64()
            .unwrap()
            * 60_000,
        config.browser_idle_timeout_ms
    );
    let automatic_hello = hello(&automatic, BrowserSurface::NotConfigured).await;
    assert_served(&automatic, &automatic_hello, supported, user_supported).await;
    assert_eq!(automatic_hello, disabled_hello);
    if !supported {
        let (_, reply) = request(
            &automatic,
            flat_tools::BROWSER_USE,
            json!({"action":"launch"}),
        )
        .await;
        assert_eq!(reply["code"], "tool_disabled", "{reply}");
        // The tool request cannot reach the launch handler on this build.
        // Call the handler directly with the bind installed by the request.
        let facts = automatic.routes.accepted_bind_for_test(4, 1).unwrap();
        assert_eq!(
            handle_browser_control(BROWSER_LAUNCH, &json!({}), &facts, &automatic).await,
            unsupported_launch_reply(),
        );
    }

    let mut explicit_config = config.clone();
    explicit_config.executable_path = Some(std::env::current_exe().unwrap());
    let explicit_surface = BrowserSurface::Available(explicit_config.clone());
    let explicit = planes(BrowserChoice::Explicit(explicit_surface.clone()), true);
    assert_eq!(
        explicit.browser_choice,
        BrowserChoice::Explicit(explicit_surface.clone())
    );
    assert_eq!(explicit.runtime_browser, Some(explicit_surface.clone()));
    assert_eq!(explicit.browser_config, Some(explicit_config));
    let explicit_hello = hello(&explicit, explicit_surface.clone()).await;
    assert_served(&explicit, &explicit_hello, supported, user_supported).await;
    // HELLO adds computer evidence and flat tools to the manifest builder's baseline.
    let fixture = planes(BrowserChoice::Explicit(explicit_surface.clone()), false);
    assert_eq!(automatic_hello, hello(&fixture, explicit_surface).await);
    let baseline =
        serde_json::to_value(manifest::build_with_browser_config("cerebellum", supported)).unwrap();
    let tools = automatic_hello["provides"][0]["tools"].as_array().unwrap();
    for baseline_tool in baseline["provides"][0]["tools"].as_array().unwrap() {
        assert!(
            tools.contains(baseline_tool),
            "HELLO omitted {baseline_tool}"
        );
    }
}

#[test]
fn automatic_pathless_real_module_passes_launch_prerequisite() {
    let planes = planes(
        BrowserChoice::Automatic {
            product: BrowserProduct::default(),
        },
        true,
    );
    let Some(BrowserSurface::Available(config)) = planes.runtime_browser.as_ref() else {
        panic!("real Automatic planes must retain an available surface");
    };
    assert_eq!(config.executable_path, None);
    assert_eq!(
        launch::browser_launch_prerequisite(
            &planes.browser_choice,
            planes.runtime_browser.as_ref(),
        ),
        None,
    );
}

#[test]
fn no_launch_service_fallback_preserves_the_explicit_path_checks() {
    let planes = planes(
        BrowserChoice::Automatic {
            product: BrowserProduct::default(),
        },
        true,
    );
    let mut config = planes.browser_config.unwrap();
    let executable = std::env::current_exe().unwrap();
    let missing = executable.join("missing");
    for (path, explicit_reply) in [
        (None, json!({"outcome": "executable_missing"})),
        (
            Some(missing.clone()),
            json!({"outcome": "executable_missing", "expected_path": missing}),
        ),
        (Some(executable), unsupported_launch_reply()),
    ] {
        config.executable_path = path;
        let explicit = BrowserChoice::Explicit(BrowserSurface::Available(config.clone()));
        assert_eq!(
            launch::no_launch_service_refusal(&planes.browser_choice, &config),
            unsupported_launch_reply(),
        );
        for choice in [BrowserChoice::Disabled, explicit] {
            assert_eq!(
                launch::no_launch_service_refusal(&choice, &config),
                explicit_reply,
            );
        }
    }
}

#[tokio::test]
async fn non_real_fixture_without_runtime_surface_keeps_browser_unconfigured() {
    let fixture = planes(BrowserChoice::Disabled, false);
    assert!(fixture.runtime_browser.is_none());
    assert_eq!(
        launch::browser_launch_prerequisite(
            &fixture.browser_choice,
            fixture.runtime_browser.as_ref(),
        ),
        None,
    );
    let fixture_hello = hello(&fixture, BrowserSurface::NotConfigured).await;
    assert_served(&fixture, &fixture_hello, false, false).await;
}

#[cfg(target_os = "linux")]
#[test]
fn debian_chromium_builds_a_pathless_service_and_retains_the_product() {
    let choice = BrowserChoice::Automatic {
        product: BrowserProduct::DebianChromium,
    };
    let planes = planes(choice.clone(), true);
    assert_eq!(planes.browser_choice, choice);
    assert_eq!(
        planes.browser_config.as_ref().unwrap().executable_path,
        None
    );
    assert!(planes.launch_service.is_some());
}
