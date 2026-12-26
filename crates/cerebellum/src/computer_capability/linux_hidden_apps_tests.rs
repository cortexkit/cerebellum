//! GNOME comes with its accessibility support off, and then an open app can be
//! missing from everything this module reads.

use cerebellum_linux::atspi::fixture::SwitchReading;

use super::*;

const LISTED: &str = "Some open apps can't be seen because the desktop's accessibility support is off. To change that, the person runs `gsettings set org.gnome.desktop.interface toolkit-accessibility true` once in a terminal, then closes the app and opens it again.";
const REFUSED: &str = "The app isn't open, or it can't be seen because the desktop's accessibility support is off. To change that, the person runs `gsettings set org.gnome.desktop.interface toolkit-accessibility true` once in a terminal, then closes the app and opens it again.";

/// The words an agent reads for this reply.
fn shown(reply: &Value) -> String {
    let encoded = crate::tool_result::encode(reply.clone()).unwrap();
    let encoded: Value = serde_json::from_slice(&encoded).unwrap();
    encoded["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn a_missing_app_is_explained_only_when_accessibility_support_is_off() {
    for reading in [
        Some(SwitchReading::On),
        Some(SwitchReading::Off),
        Some(SwitchReading::Unreadable),
        Some(SwitchReading::Slow),
        // A desktop without the service.
        None,
    ] {
        let off = reading == Some(SwitchReading::Off);
        let bus = TestAtspiBus::start().await;
        let _editor = bus.app("Semantic Editor").await;
        let switch = match reading {
            Some(reading) => Some(bus.serve_accessibility_switch(reading).await),
            None => None,
        };
        // The stand-in serves the session bus and the accessibility bus in one.
        let (planes, _) = rig_with(
            SessionKind::Wayland,
            bus.selected.clone(),
            false,
            Environment::from([(
                "DBUS_SESSION_BUS_ADDRESS".into(),
                bus.selected.address.clone(),
            )]),
            false,
            |_| {},
        );

        let found = wire(&planes, "list_apps", json!({"text_filter":"semantic"})).await;
        assert!(state_text(&found).contains("Semantic Editor"), "{found}");
        assert!(found.get("remedy").is_none(), "{found}");
        if let Some(switch) = &switch {
            assert_eq!(switch.reads(), 0, "nothing was missing, so nothing to ask");
        }

        let started = std::time::Instant::now();
        let missing = wire(&planes, "list_apps", json!({"text_filter":"firefox"})).await;
        let refused = wire(&planes, "read_state", json!({"target":"Firefox"})).await;
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{reading:?} held the replies back"
        );
        if let Some(switch) = &switch {
            assert_eq!(switch.reads(), 2, "{reading:?}");
        }

        assert_eq!(state_text(&missing).contains(LISTED), off, "{missing}");
        assert_eq!(
            missing.get("remedy"),
            off.then(|| json!(LISTED)).as_ref(),
            "{reading:?}"
        );
        assert_eq!(shown(&missing).contains(LISTED), off, "{reading:?}");

        assert_eq!(refused["outcome"], "not_running", "{refused}");
        let expected = if off {
            REFUSED
        } else {
            "start the application, then retry"
        };
        assert_eq!(refused["remedy"], expected, "{reading:?}");
        let words = shown(&refused);
        assert_eq!(words.contains(REFUSED), off, "{words}");
        // "Not running" is only what the reading suggests while apps are hidden.
        assert_eq!(words.contains("Not running."), !off, "{words}");
    }
}
