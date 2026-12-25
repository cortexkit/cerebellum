use super::*;
use crate::computer::platform::{
    ImmutableReleaseInputs, StartupCapabilityProbe, VocabularyDigestInputs,
    COMPUTER_ACTION_VOCABULARY_SHA256,
};

const RELEASE: Build = Build {
    counts_desk_check_keys: false,
    button_recovery_measured: false,
};
const BUTTONS_MEASURED: Build = Build {
    button_recovery_measured: true,
    ..RELEASE
};

type Set = fn(&mut ImmutableReleaseInputs, Option<String>);

const IDENTITY: (Set, &str) = (
    |inputs, value| inputs.windows_app_identity_review_revision = value,
    "windows app identity review unbound",
);
const STATE: (Set, &str) = (
    |inputs, value| inputs.windows_app_state_review_revision = value,
    "windows app state review unbound",
);
const LAUNCH: (Set, &str) = (
    |inputs, value| inputs.windows_app_launch_review_revision = value,
    "windows app launch review unbound",
);
const ELEMENT: (Set, &str) = (
    |inputs, value| inputs.windows_element_addressed_review_revision = value,
    "windows element-addressed review unbound",
);
const FRONTING: (Set, &str) = (
    |inputs, value| inputs.windows_fronting_review_revision = value,
    "windows fronting review unbound",
);
const BRACKET: (Set, &str) = (
    |inputs, value| inputs.windows_input_bracket_review_revision = value,
    "windows input bracket review unbound",
);
const TAKEOVER: (Set, &str) = (
    |inputs, value| inputs.windows_takeover_review_revision = value,
    "windows takeover review unbound",
);
const SIGNING: (Set, &str) = (
    |inputs, value| inputs.release_signing_topology_revision = value,
    "release signing topology unbound",
);
const KEYS: [(Set, &str); 8] = [
    IDENTITY, STATE, LAUNCH, ELEMENT, FRONTING, BRACKET, TAKEOVER, SIGNING,
];

fn needed(name: &str) -> Vec<(Set, &'static str)> {
    match name {
        "computer.read_state" | "computer.list_apps" => vec![IDENTITY, STATE, SIGNING],
        "computer.open_app" => vec![IDENTITY, LAUNCH, SIGNING],
        "computer.press_element" | "computer.press_point" | "computer.write_text" => {
            vec![IDENTITY, STATE, ELEMENT, SIGNING]
        }
        "computer.type" | "computer.keys" => {
            vec![IDENTITY, STATE, FRONTING, BRACKET, SIGNING]
        }
        "computer.takeover_move"
        | "computer.takeover_scroll"
        | "computer.takeover_click"
        | "computer.takeover_drag" => {
            vec![IDENTITY, STATE, FRONTING, BRACKET, TAKEOVER, SIGNING]
        }
        other => panic!("no Windows keys written down for {other}"),
    }
}

const ROWS: [&str; 12] = [
    "computer.read_state",
    "computer.list_apps",
    "computer.open_app",
    "computer.press_element",
    "computer.press_point",
    "computer.write_text",
    "computer.type",
    "computer.keys",
    "computer.takeover_move",
    "computer.takeover_scroll",
    "computer.takeover_click",
    "computer.takeover_drag",
];

fn context(keys: &[(Set, &str)], value: &str) -> ComputerCapabilityAdvertisementContext {
    let digest = || Some(COMPUTER_ACTION_VOCABULARY_SHA256.to_owned());
    let mut inputs = ImmutableReleaseInputs {
        vocabulary_digests: VocabularyDigestInputs {
            manifest_digest: digest(),
            source_lock_digest: digest(),
            computed_artifact_digest: digest(),
        },
        ..Default::default()
    };
    for (set, _) in keys {
        set(&mut inputs, Some(value.to_owned()));
    }
    ComputerCapabilityAdvertisementContext {
        inputs,
        startup: StartupCapabilityProbe {
            windows_elevation: WindowsElevation::Medium,
            ..Default::default()
        },
        permissions: Default::default(),
    }
}

#[test]
fn every_windows_row_needs_exactly_its_own_review_keys() {
    for name in ROWS {
        assert!(is_row(name));
        let keys = needed(name);
        assert_eq!(
            blocked_in(BUTTONS_MEASURED, &context(&keys, "reviewed"), name),
            None,
            "{name}"
        );
        for missing in &keys {
            let rest: Vec<_> = KEYS
                .into_iter()
                .filter(|(_, reason)| *reason != missing.1)
                .collect();
            for (value, reason) in [(None, "left out"), (Some(""), "empty")] {
                let mut context = context(&rest, "reviewed");
                missing.0(&mut context.inputs, value.map(str::to_owned));
                assert_eq!(
                    blocked_in(BUTTONS_MEASURED, &context, name),
                    Some(missing.1),
                    "{name} with a key {reason}"
                );
            }
        }
    }
    assert!(!is_row("computer.wait"));
}

#[test]
fn a_windows_row_needs_the_vocabulary_and_ordinary_rights() {
    for name in ROWS {
        let mut unresolved = context(&KEYS, "reviewed");
        unresolved.inputs.vocabulary_digests.manifest_digest = None;
        assert_eq!(
            blocked_in(BUTTONS_MEASURED, &unresolved, name),
            Some("computer action vocabulary input unresolved")
        );
        for (elevation, reason) in [
            (
                WindowsElevation::ElevatedOrAboveMedium,
                "cerebellum is running elevated",
            ),
            (
                WindowsElevation::UnreadableOrBelowMedium,
                "integrity unreadable",
            ),
        ] {
            let mut context = context(&KEYS, "reviewed");
            context.startup.windows_elevation = elevation;
            assert_eq!(blocked_in(BUTTONS_MEASURED, &context, name), Some(reason));
        }
    }
}

#[test]
fn click_and_drag_wait_for_the_button_measurement_whatever_is_reviewed() {
    let all = context(&KEYS, "reviewed");
    for name in BUTTON_ROWS {
        assert_eq!(
            blocked_in(RELEASE, &all, name),
            Some(BUTTON_RECOVERY_UNMEASURED)
        );
        assert_eq!(blocked(&all, name), Some(BUTTON_RECOVERY_UNMEASURED));
        assert_eq!(blocked_in(BUTTONS_MEASURED, &all, name), None);
    }
    for name in KEYBOARD_ROWS.into_iter().chain(POINTER_ROWS) {
        assert_eq!(blocked_in(RELEASE, &all, name), None);
    }
}

#[test]
fn desk_check_keys_open_nothing_in_a_release_build() {
    let desk_check = Build {
        counts_desk_check_keys: true,
        ..BUTTONS_MEASURED
    };
    for name in ROWS {
        assert_eq!(
            blocked_in(desk_check, &context(&KEYS, "desk-check-only/x"), name),
            None
        );
        for (set, reason) in needed(name) {
            let mut context = context(&KEYS, "reviewed");
            set(&mut context.inputs, Some("desk-check-only/x".into()));
            assert_eq!(
                blocked_in(BUTTONS_MEASURED, &context, name),
                Some(reason),
                "{name}"
            );
        }
    }
}

/// What a build with these keys announces on the system the test runs on.
fn announced(context: &ComputerCapabilityAdvertisementContext) -> (Vec<String>, serde_json::Value) {
    (
        crate::computer_release_evidence(context).advertised_capabilities,
        serde_json::to_value(crate::build_manifest_with_computer_plane(
            "fixture", context,
        ))
        .unwrap(),
    )
}

/// The keys `scripts/release-build.sh` binds: those of the other systems, and an
/// old Windows one for `computer.wait`, which serves nothing without the app
/// identity key.
fn release_keys() -> Vec<(Set, &'static str)> {
    let mut keys = vec![SIGNING];
    let shared: [Set; 11] = [
        |inputs, value| inputs.windows_actuation_review_revision = value,
        |inputs, value| inputs.attendance_contract_owner = value,
        |inputs, value| inputs.attendance_contract_revision = value,
        |inputs, value| inputs.input_review_revision = value,
        |inputs, value| inputs.global_dispatch_review_revision = value,
        |inputs, value| inputs.capture_review_revision = value,
        |inputs, value| inputs.app_state_review_revision = value,
        |inputs, value| inputs.element_addressed_review_revision = value,
        |inputs, value| inputs.takeover_dispatch_review_revision = value,
        |inputs, value| inputs.takeover_pointer_fronting_review_revision = value,
        |inputs, value| inputs.app_use_fronting_review_revision = value,
    ];
    keys.extend(shared.map(|set| (set, "")));
    keys
}

#[test]
fn the_windows_keys_change_what_a_build_serves_on_windows_only() {
    let release = context(&release_keys(), "reviewed");
    let with_windows_keys = context(&[release_keys(), KEYS.to_vec()].concat(), "reviewed");
    if cfg!(windows) {
        assert!(
            announced(&release).0.is_empty(),
            "a release build of today serves no computer action on Windows"
        );
        assert_eq!(
            announced(&with_windows_keys)
                .0
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>(),
            ROWS.into_iter()
                .filter(|name| !BUTTON_ROWS.contains(name))
                .chain(["computer.wait"])
                .map(str::to_owned)
                .collect()
        );
    } else {
        assert_eq!(announced(&release), announced(&with_windows_keys));
    }
    if cfg!(target_os = "macos") {
        assert!(announced(&release)
            .0
            .iter()
            .any(|row| row == "computer.type"));
    }
}

/// Whoever starts it as administrator gets no Computer Use tool at all, not one
/// that can only wait.
#[test]
fn a_module_with_administrator_rights_announces_no_computer_action() {
    let keys = [release_keys(), KEYS.to_vec()].concat();
    for elevation in [
        WindowsElevation::ElevatedOrAboveMedium,
        WindowsElevation::UnreadableOrBelowMedium,
    ] {
        let mut context = context(&keys, "reviewed");
        context.startup.windows_elevation = elevation;
        assert!(blocked(&context, WAIT_ROW).is_some());
        if cfg!(windows) {
            assert!(announced(&context).0.is_empty());
        }
    }
}

/// The desktop code is reviewed as one piece, so a release has all of its keys, each
/// naming the same commit, or none.
#[test]
fn the_release_script_binds_every_windows_desktop_key_or_none() {
    let script = include_str!("../../../../scripts/release-build.sh");
    let bound: std::collections::BTreeMap<_, _> = script
        .lines()
        .filter_map(|line| line.strip_prefix("export CEREBELLUM_WINDOWS_"))
        .filter_map(|line| line.split_once("_REVIEW_REVISION=\""))
        .filter(|(key, _)| !["ACTUATION", "AGENT_BROWSER"].contains(key))
        .collect();
    let Some((_, first)) = bound.first_key_value() else {
        return;
    };
    let (_, commit) = first.split_once('@').expect("a key names its commit");
    let expected = [
        ("APP_IDENTITY", "app-identity"),
        ("APP_LAUNCH", "app-launch"),
        ("APP_STATE", "app-state"),
        ("CAPTURE", "capture"),
        ("ELEMENT_ADDRESSED", "element-addressed"),
        ("FRONTING", "fronting"),
        ("INPUT_BRACKET", "input-bracket"),
        ("TAKEOVER", "takeover"),
    ];
    assert_eq!(bound.len(), expected.len(), "{bound:?}");
    for (key, name) in expected {
        assert_eq!(bound[key], format!("windows-{name}-review/v1@{commit}"));
    }
}

#[test]
fn the_person_watch_runs_for_every_row_that_can_front() {
    let watched: Vec<_> = ROWS
        .into_iter()
        .filter(|name| needs_person_watch(name))
        .collect();
    assert_eq!(
        watched,
        [
            "computer.press_element",
            "computer.type",
            "computer.keys",
            "computer.takeover_move",
            "computer.takeover_scroll",
            "computer.takeover_click",
            "computer.takeover_drag",
        ]
    );
}
