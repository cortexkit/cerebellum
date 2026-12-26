use super::*;
use crate::app_state::render::is_session_ending_title_for;
use std::cell::Cell;

thread_local! {
    static SCOPED_UIA_CALLS: Cell<usize> = const { Cell::new(0) };
}

// Measure submissions on the calling thread, including ones refused before
// a worker starts. Other tests may independently use the real UIA client.
pub(super) fn with_scoped_uia<T, E>(
    pid: u32,
    generation: u64,
    end: Instant,
    run: impl FnOnce(&ScopedUia) -> Result<T, E> + Send + 'static,
) -> Result<T, E>
where
    T: Send + 'static,
    E: From<AccessibilityReadFailure> + Send + 'static,
{
    SCOPED_UIA_CALLS.set(SCOPED_UIA_CALLS.get() + 1);
    cerebellum_windows::with_scoped_uia(pid, generation, end, run)
}

#[test]
fn windows_running_instances_refuse_a_blocked_sibling_of_the_same_principal() {
    use crate::platform::windows::identity::RunningIdentity;

    let live = LiveIdentity {
        principal: Principal::Signed {
            root: [0; 32],
            cn: "Fixture".into(),
            organization: String::new(),
            program: "fixture.exe".into(),
        },
        image_path: r"C:\Fixture\fixture.exe".into(),
        image_name: "fixture.exe".into(),
        original_filename: None,
        display_name: "Fixture".into(),
        generation: 10,
        session_writable: false,
        package: None,
    };
    let blocked = |app: &LiveIdentity| app.image_name == "Alfonso.exe";
    let reading = |pid, identity| RunningIdentity {
        pid,
        identity,
        window_count: 1,
    };
    let allowed = IdentityInventory {
        apps: vec![reading(1, live.clone())],
        ..Default::default()
    };
    let principal = live.principal.clone();
    assert_eq!(
        instances_for_principal(allowed, &principal, blocked)
            .unwrap()
            .len(),
        1
    );

    for (apps, found) in [(vec![reading(1, live.clone())], 1), (Vec::new(), 0)] {
        let beside_an_unread_window = IdentityInventory {
            apps,
            unattributed_windows: 1,
            ..Default::default()
        };
        assert_eq!(
            instances_for_principal(beside_an_unread_window, &principal, blocked)
                .unwrap()
                .len(),
            found
        );
    }

    let mut sibling = live.clone();
    sibling.image_name = "Alfonso.exe".into();
    let colliding = IdentityInventory {
        apps: vec![reading(1, live), reading(2, sibling)],
        ..Default::default()
    };
    assert!(
        matches!(
            instances_for_principal(colliding, &principal, blocked),
            Err(AppStateReadError::Unreadable)
        ),
        "blocked instance made another instance appear unique"
    );
}

#[test]
fn native_client_initializes_on_a_windowless_mta() {
    assert!(WindowsAppStateSource::client_available());
}

#[test]
fn maps_ax_roles_without_promoting_document_to_web_area() {
    use super::uia::role;
    for (control, expected) in [
        (50000, "AXButton"),
        (50002, "AXCheckBox"),
        (50003, "AXComboBox"),
        (50004, "AXTextField"),
        (50009, "AXMenu"),
        (50010, "AXMenuBar"),
        (50011, "AXMenuItem"),
        (50013, "AXRadioButton"),
        (50030, "AXTextArea"),
        (50032, "AXWindow"),
        (50026, "uia_control_type:50026"),
    ] {
        assert_eq!(role(control, false, false, false), expected);
    }
    assert_eq!(role(50011, false, false, true), "AXMenuBarItem");
    assert_eq!(role(50026, false, true, false), "AXWindow");
    assert_eq!(role(50004, true, false, false), "AXSecureTextField");
}

#[test]
fn windows_picture_shell_rejects_title_bar_and_button_children() {
    use super::uia::role;

    let window = RawElement::fixture(1, &role(50025, false, true, false));
    let mut raw = RawAppState {
        roots: vec![window.clone()],
        focused: None,
        unreadable_subtrees: 0,
        limits_hit: ReadLimitsHit::default(),
    };
    assert!(raw.is_complete());
    assert!(is_empty_shell_window(&raw.roots[0]));

    for control in [50037, 50000] {
        let mut child = RawElement::fixture(2, &role(control, false, false, false));
        child.enabled = false;
        raw.roots[0] = window.clone().with_children(vec![child]);
        assert!(raw.is_complete());
        assert!(!is_empty_shell_window(&raw.roots[0]), "control {control}");
    }
}

#[test]
fn windows_bounded_number_reads_only_the_grants_checked_key() {
    let source = WindowsAppStateSource::new(|_| false);
    let target = ProcessGrant {
        pid: 44,
        bundle_identity: "fixture".into(),
        process_generation_evidence: "52".into(),
    };
    let handle = |pid, generation, hwnd| -> ElementHandle {
        Arc::new(Element {
            key: ElementKey {
                pid,
                generation,
                hwnd,
                runtime_id: vec![1],
                fingerprint: Fingerprint {
                    control_type: 50025,
                    automation_id: String::new(),
                    class_name: String::new(),
                },
            },
            proof: FrameProof::for_test(hwnd, pid, generation),
            name: String::new(),
        })
    };
    let bound = Instant::now() + Duration::from_secs(1);
    let calls = SCOPED_UIA_CALLS.get();
    for (pid, generation, hwnd, expected) in [
        (44, 52, 33, Some(33)),
        (44, 52, 0, None),
        (45, 52, 33, None),
        (44, 53, 33, None),
    ] {
        assert_eq!(
            source.element_window_number_until(&target, &handle(pid, generation, hwnd), bound),
            expected,
        );
    }
    let malformed = ProcessGrant {
        process_generation_evidence: "not a generation".into(),
        ..target
    };
    assert_eq!(
        source.element_window_number_until(&malformed, &handle(44, 52, 33), bound),
        None,
    );
    assert_eq!(SCOPED_UIA_CALLS.get(), calls);
}

#[test]
fn windows_menu_titles_do_not_change_the_shared_title_floor() {
    for title in ["Sign out", "Lock", "Switch user", "Hibernate", "Disconnect"] {
        assert!(is_session_ending_title_for(title, true), "{title}");
        assert!(!is_session_ending_title_for(title, false), "{title}");
    }
    assert!(is_session_ending_title_for(" Loc\u{212A}...  ", true));
    assert!(is_session_ending_title_for("  LOCK...  ", true));
    assert!(!is_session_ending_title_for("Lock formatting", true));
    assert!(is_session_ending_title_for("Lock Screen", false));
}

#[test]
fn windows_shared_defaults_expose_no_input_or_installed_state() {
    let source = WindowsAppStateSource::new(|_| false);
    let target = ProcessGrant {
        pid: 1,
        bundle_identity: "fixture".into(),
        process_generation_evidence: "1".into(),
    };
    assert!(source.time_since_last_input().is_none());
    assert!(matches!(
        source.hardware_input(&target),
        Err(ElementActionError::UnsupportedOnPlatform)
    ));
    assert!(source.cursor_window(&target, None).is_none());
    let installed = source.installed_apps(Duration::from_secs(2));
    assert!(!installed.complete);
    assert!(installed.apps.is_empty());
}
