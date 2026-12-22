//! Windows refuses unsupported actions before entering either browser backend.

use crate::{browser, flat_tools, management, Value};

pub(super) struct Refusal {
    pub code: &'static str,
    pub message: &'static str,
}

const USER_BROWSER: Refusal = Refusal {
    code: "user_browser_not_supported",
    message: "This build cannot control the person's browser yet. Call browser_use with browser:\"own\" and action:\"status\" to check the Fonso browser instead.",
};

const ACTION_WITHHELD: Refusal = Refusal {
    code: "browser_action_not_supported",
    message: "This browser action is not available in this build yet. Call browser_use with browser:\"own\" and action:\"status\" to check the Fonso browser; do not retry the unavailable action.",
};

const IMPORT_BLOCKED_BY_CHROME: Refusal = Refusal {
    code: "login_import_blocked_by_chrome",
    message: "Chrome on Windows protects your saved sign-ins so that only your own Chrome can read them. Sign in inside the Fonso browser instead.",
};

// Keep flat and legacy calls behind the same row, so a withheld action cannot
// reach its backend by switching API surfaces.
const OWN_ACTIONS: &[(&str, &str, Refusal)] = &[
    #[cfg(not(windows_agent_browser_reviewed))]
    ("present", management::PRESENT, ACTION_WITHHELD),
    #[cfg(not(windows_agent_browser_reviewed))]
    ("resume", management::RESUME, ACTION_WITHHELD),
    #[cfg(not(windows_agent_browser_reviewed))]
    ("fill_login", browser::fill::FILL_LOGIN, ACTION_WITHHELD),
    (
        "import_login",
        management::IMPORT_LOGIN,
        // The management alias still refuses direct calls when
        // the Windows agent browser review is unbound. Keep the generic refusal then.
        if cfg!(windows_agent_browser_reviewed) {
            IMPORT_BLOCKED_BY_CHROME
        } else {
            ACTION_WITHHELD
        },
    ),
];

pub(super) fn tool_refusal(name: &str, arguments: &Value) -> Option<&'static Refusal> {
    tool_refusal_for(name, arguments, |_| true)
}

pub(super) fn tool_dispatch_refusal(name: &str, arguments: &Value) -> Option<&'static Refusal> {
    // Let management aliases run the management route's authorization checks
    // before consulting the table there.
    tool_refusal_for(name, arguments, |legacy| {
        legacy == browser::fill::FILL_LOGIN
    })
}

fn tool_refusal_for(
    name: &str,
    arguments: &Value,
    allows_row: impl Fn(&str) -> bool,
) -> Option<&'static Refusal> {
    if name != flat_tools::BROWSER_USE {
        return legacy_tool_refusal(name);
    }
    match arguments.get("browser") {
        Some(target) if target == "user" => {
            return (!crate::user_browser_bridge::windows_build_admits()).then_some(&USER_BROWSER);
        }
        Some(target) if target != "own" => return None,
        _ => {}
    }
    let action = arguments.get("action")?.as_str()?;
    OWN_ACTIONS.iter().find_map(|(flat, legacy, refusal)| {
        (*flat == action && allows_row(legacy)).then_some(refusal)
    })
}

pub(super) fn legacy_tool_refusal(name: &str) -> Option<&'static Refusal> {
    if name == browser::fill::FILL_LOGIN {
        return legacy_refusal(name);
    }
    None
}

pub(super) fn management_refusal(method: &str) -> Option<&'static Refusal> {
    if method == browser::fill::FILL_LOGIN {
        return None;
    }
    legacy_refusal(method)
}

fn legacy_refusal(name: &str) -> Option<&'static Refusal> {
    OWN_ACTIONS
        .iter()
        .find_map(|(_, legacy, refusal)| (*legacy == name).then_some(refusal))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{json, Arc, Flags, Frame, FrameType, HealthState, Planes, Priority};

    async fn tool(planes: &Planes, corr: u64, name: &str, args: Value) -> (FrameType, Value) {
        tool_with_expected_admission(planes, corr, name, args, false).await
    }

    async fn tool_with_expected_admission(
        planes: &Planes,
        corr: u64,
        name: &str,
        args: Value,
        admitted: bool,
    ) -> (FrameType, Value) {
        let frame = Frame::build(
            FrameType::Request,
            Flags::new(false, Priority::Interactive, false),
            10,
            1,
            corr,
            serde_json::to_vec(&json!({"name":name, "arguments":args})).unwrap(),
        )
        .unwrap();
        crate::install_test_bind(&planes.routes, &frame);
        let _cancellation = planes.cancellations.register((10, 1, corr));
        let arrival = crate::browser_queue::arrive(&frame, planes);
        let queued = arrival.is_some();
        let (writer, mut replies) = tokio::sync::mpsc::channel(8);
        let call = crate::CallObservation::new();
        crate::browser_queue::scope(
            arrival,
            crate::handle_tool_request(frame, &writer, planes, &call, Default::default()),
        )
        .await
        .unwrap();
        let reply = replies.try_recv().expect("one terminal reply");
        assert!(replies.try_recv().is_err());
        let body = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(queued, admitted, "browser queue admission: {body}");
        assert_eq!(
            call.commit_point.load(std::sync::atomic::Ordering::SeqCst),
            admitted,
            "browser dispatch path: {body}"
        );
        (reply.header.ty, body)
    }

    #[cfg(not(windows_agent_browser_reviewed))]
    #[tokio::test]
    async fn windows_browser_unbound_direct_calls_stay_out_of_backend() {
        let planes = Planes::new(Arc::new(HealthState::new()));
        assert!(planes.browser_config.is_some());
        assert!(!planes.browser_admitted());
        for (corr, action, target) in [
            (1, "launch", "own"),
            (2, "launch", "user"),
            (3, "import_login", "own"),
            (4, "fill_login", "own"),
            (5, "present", "own"),
            (6, "resume", "own"),
        ] {
            let (kind, reply) = tool(
                &planes,
                corr,
                flat_tools::BROWSER_USE,
                json!({"action":action,"browser":target}),
            )
            .await;
            assert_eq!(kind, FrameType::Error);
            assert_eq!(reply["code"], "tool_disabled", "{reply}");
        }
        let (kind, reply) = tool(
            &planes,
            7,
            browser::fill::FILL_LOGIN,
            json!({"secret":"fixture"}),
        )
        .await;
        assert_eq!(kind, FrameType::Error);
        assert_eq!(reply["code"], "capability_not_admitted", "{reply}");
        for (corr, method) in [
            (8, management::IMPORT_LOGIN),
            (9, management::PRESENT),
            (10, management::RESUME),
        ] {
            let (kind, reply) = management_call(&planes, corr, method, json!({})).await;
            assert_refused(kind, &reply, "browser_action_not_supported");
        }
    }

    fn assert_refused(kind: FrameType, reply: &Value, code: &str) {
        assert_eq!(kind, FrameType::Error, "{reply}");
        assert_eq!(reply["code"], code, "{reply}");
        assert!(
            reply["message"]
                .as_str()
                .unwrap()
                .contains("Call browser_use with browser:\"own\" and action:\"status\""),
            "{reply}"
        );
    }

    #[cfg(windows_agent_browser_reviewed)]
    fn assert_import_refused(kind: FrameType, reply: &Value) {
        assert_eq!(kind, FrameType::Error, "{reply}");
        assert_eq!(reply["code"], "login_import_blocked_by_chrome", "{reply}");
        assert_eq!(
            reply["message"],
            "Chrome on Windows protects your saved sign-ins so that only your own Chrome can read them. Sign in inside the Fonso browser instead.",
            "{reply}"
        );
    }

    async fn management_call(
        planes: &Planes,
        corr: u64,
        method: &str,
        params: Value,
    ) -> (FrameType, Value) {
        let frame = Frame::build(
            FrameType::Request,
            Flags::new(false, Priority::Interactive, false),
            10,
            1,
            corr,
            serde_json::to_vec(&json!({"method":method,"params":params})).unwrap(),
        )
        .unwrap();
        crate::install_test_bind(&planes.routes, &frame);
        let facts = planes.routes.get(10, 1).unwrap();
        let (writer, mut replies) = tokio::sync::mpsc::channel(8);
        crate::handle_management_request_observed(frame, &writer, &facts, planes, None)
            .await
            .unwrap();
        let reply = replies.try_recv().expect("management alias must refuse");
        assert!(replies.try_recv().is_err());
        (
            reply.header.ty,
            serde_json::from_slice(&reply.body).unwrap(),
        )
    }

    fn bridge_build_reviewed() -> bool {
        cerebellum_bridge_protocol::classify_bridge_gate(
            option_env!("CEREBELLUM_WINDOWS_USER_BROWSER_REVIEW_REVISION"),
            option_env!("CEREBELLUM_BRIDGE_PEER_PUBLIC_KEY"),
        )
        .is_some()
    }

    #[cfg(windows_agent_browser_reviewed)]
    #[tokio::test]
    async fn windows_browser_bound_refuses_user_before_the_bridge() {
        if bridge_build_reviewed() {
            return;
        }
        let planes = Planes::new(Arc::new(HealthState::new()));
        assert!(crate::browser_build_admits());
        assert!(planes.browser_admitted());
        let (kind, reply) = tool(
            &planes,
            1,
            flat_tools::BROWSER_USE,
            json!({"action":"status","browser":"user"}),
        )
        .await;
        assert_refused(kind, &reply, "user_browser_not_supported");
        assert_eq!(reply["browser"], "user", "{reply}");
    }

    #[tokio::test]
    async fn windows_user_browser_flat_admission_matches_build_reviews_and_key() {
        enum Admission {
            Disabled,
            AgentOnly,
            Both,
        }

        let expected = match std::env::var("EXPECT_CHROME_TOOL_ADMISSION").as_deref() {
            Ok("disabled") => Admission::Disabled,
            Ok("agent-only") => Admission::AgentOnly,
            Ok("both") => Admission::Both,
            Err(std::env::VarError::NotPresent) => {
                if !cfg!(windows_agent_browser_reviewed) {
                    Admission::Disabled
                } else if bridge_build_reviewed() {
                    Admission::Both
                } else {
                    Admission::AgentOnly
                }
            }
            other => panic!(
                "expected EXPECT_CHROME_TOOL_ADMISSION=both|agent-only|disabled, got {other:?}"
            ),
        };
        let planes = Planes::new(Arc::new(HealthState::new()));
        assert!(planes.enforce_windows_browser_refusals());
        assert!(planes.user_browser.connected_epoch().is_none());
        assert_eq!(
            planes.browser_admitted(),
            !matches!(expected, Admission::Disabled)
        );
        for (corr, args) in [
            (1, json!({"action":"status", "browser":"user"})),
            (
                2,
                json!({"action":"open_tab", "browser":"user", "url":"https://example.test/"}),
            ),
            (
                3,
                json!({"action":"release_tab", "browser":"user", "tab":"tab-1"}),
            ),
        ] {
            let (kind, reply) = tool_with_expected_admission(
                &planes,
                corr,
                flat_tools::BROWSER_USE,
                args,
                matches!(expected, Admission::Both),
            )
            .await;
            assert_eq!(reply["browser"], "user", "{reply}");
            match expected {
                Admission::Disabled => {
                    assert_eq!(kind, FrameType::Error, "{reply}");
                    assert_eq!(reply["code"], "tool_disabled", "{reply}");
                }
                Admission::AgentOnly => assert_refused(kind, &reply, "user_browser_not_supported"),
                Admission::Both if corr == 1 => {
                    assert_eq!(kind, FrameType::Response, "{reply}");
                    assert_eq!(reply["outcome"], "ok", "{reply}");
                    assert_eq!(reply["connected"], false, "{reply}");
                    assert_eq!(reply["tabs"], json!([]), "{reply}");
                }
                Admission::Both => {
                    assert_eq!(kind, FrameType::Response, "{reply}");
                    assert_eq!(reply["outcome"], "refused", "{reply}");
                    assert_eq!(reply["reason"], "not_connected", "{reply}");
                    assert_eq!(reply["input_dispatched"], false, "{reply}");
                }
            }
        }
    }

    #[cfg(windows_agent_browser_reviewed)]
    #[test]
    fn windows_browser_bound_import_keeps_tool_definition_bytes() {
        let names = crate::tool_provider::browser_tools()
            .into_iter()
            .map(|tool| tool.name)
            .collect::<Vec<_>>();
        let definition = flat_tools::browser_tool(&names).unwrap();
        let bytes = serde_json::to_vec(&json!({
            "name": definition.name,
            "description": definition.description,
            "input_schema": definition.schema,
        }))
        .unwrap();
        assert_eq!(
            crate::manifest::sha256_hex(&bytes),
            "91e5b155a33359d1f6ad963c759db603172c91027871e400caab39e6e3b1768a",
            "the release-bound Windows browser_use definition must match the frozen definition"
        );
    }

    #[cfg(windows_agent_browser_reviewed)]
    #[tokio::test]
    async fn windows_browser_bound_withheld_table_never_dispatches() {
        let planes = Planes::new(Arc::new(HealthState::new()));
        assert_eq!(
            OWN_ACTIONS
                .iter()
                .map(|(action, method, _)| (*action, *method))
                .collect::<Vec<_>>(),
            [("import_login", management::IMPORT_LOGIN)]
        );
        let (kind, reply) = tool(
            &planes,
            1,
            flat_tools::BROWSER_USE,
            json!({"action":"import_login", "browser":"own"}),
        )
        .await;
        assert_import_refused(kind, &reply);
        let (kind, reply) = management_call(&planes, 2, management::IMPORT_LOGIN, json!({})).await;
        assert_import_refused(kind, &reply);
    }

    #[cfg(windows_agent_browser_reviewed)]
    async fn assert_import_store_withheld(contents: &[u8], lock_store: bool) {
        use crate::windows_launch::discovery::DiscoveryRoots;
        use std::fs::{self, File, OpenOptions};
        use std::os::windows::fs::OpenOptionsExt;

        let scratch = cortexkit_test_support::ScratchDir::new("windows-withheld-import");
        let local_app_data = scratch.join("LocalAppData");
        let source = local_app_data.join("Google/Chrome/User Data/Default/Network");
        let store = source.join("Cookies");
        fs::create_dir_all(&source).unwrap();
        fs::write(&store, contents).unwrap();
        let lock = lock_store.then(|| {
            let lock = OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&store)
                .unwrap();
            assert_eq!(File::open(&store).unwrap_err().raw_os_error(), Some(32));
            lock
        });
        let state = scratch.join("state");
        fs::create_dir(&state).unwrap();
        let state = state.canonicalize().unwrap();
        let environment = vec![(
            "LOCALAPPDATA".into(),
            local_app_data.clone().into_os_string(),
        )];
        let (planes, _) = Planes::with_windows_browser_test_root(
            Arc::new(HealthState::new()),
            Planes::short_test_browser_config(),
            &state,
            DiscoveryRoots::new(None, None, Some(local_app_data)),
            environment,
        )
        .unwrap();
        assert!(planes.browser_admitted());
        let origin = "https://example.test";
        let (kind, flat_reply) = tool(
            &planes,
            1,
            flat_tools::BROWSER_USE,
            json!({"action":"import_login", "browser":"own", "origin":origin}),
        )
        .await;
        assert_import_refused(kind, &flat_reply);
        let (kind, management_reply) = management_call(
            &planes,
            2,
            management::IMPORT_LOGIN,
            json!({"origin":origin}),
        )
        .await;
        assert_import_refused(kind, &management_reply);
        assert_eq!(flat_reply["message"], management_reply["message"]);
        drop(lock);
        assert_eq!(fs::read(&store).unwrap(), contents);
    }

    #[cfg(windows_agent_browser_reviewed)]
    #[tokio::test]
    async fn windows_browser_bound_import_refuses_mixed_store() {
        // The dispatcher must refuse before SQLite could parse the source.
        // Opaque row markers suffice; there is no real cookie data in the fixture.
        assert_import_store_withheld(b"v10-fictional-row\nv20-fictional-row", false).await;
    }

    #[cfg(windows_agent_browser_reviewed)]
    #[tokio::test]
    async fn windows_browser_bound_import_refuses_locked_store() {
        assert_import_store_withheld(b"v10-fictional-row", true).await;
    }
}
