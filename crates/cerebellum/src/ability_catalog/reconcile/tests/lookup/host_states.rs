//! Installations that mix usable, damaged, revoked, staged and merely downloaded
//! abilities. Every check expects what this test program was compiled to allow.
//! Nothing here switches installed-ability support on or off while it runs.

use super::*;
use crate::ability_catalog::reconcile::records::Unsupported;

const HOST_REVIEWED: bool = cfg!(ability_package_host_reviewed);

/// An installed ability, its dependency, a staged ability whose activation was
/// never confirmed, and an ability that was only downloaded.
fn list_packages() -> [(Published, Value); 4] {
    [
        publish_fixture(calendar_fixture(), FIRST_PARTY, "3.0.0", "root", true),
        packages(DEP, "1.0.0", "dep", false),
        packages(STAGED, "1.0.0", "staged", true),
        packages(PREFETCHED, "1.0.0", "only-copy", true),
    ]
}

/// Leaves the installed ability's module damaged. Returns the pin of the
/// package that was only downloaded.
pub(super) async fn prepare_list(home: &Home, install: &Loaded) -> Value {
    let [(root, pin), (dep, dep_pin), (staged, staged_pin), (unapplied, unapplied_pin)] =
        list_packages();
    let (removed, removed_pin) = packages(REMOVED, "1.0.0", "old", true);
    catalog_io!(run(
        install,
        &active(
            1,
            "old",
            &[pin.clone(), dep_pin.clone(), removed_pin],
            vec![root, dep, removed],
        ),
        "1",
    ))
    .await
    .unwrap();
    let current_pins = [pin.clone(), dep_pin];
    let mut current = active(2, "current", &current_pins, vec![]);
    current.generation["active"]["consumers"] = json!(["cerebellum"]);
    catalog_io!(run(install, &current, "2")).await.unwrap();

    let mut next_pins = current_pins.to_vec();
    next_pins.push(staged_pin.clone());
    let mut route = next(3, &next_pins, vec![staged]);
    route.ack = Err(CallError::Transport);
    catalog_io!(run(install, &route, "3")).await.unwrap_err();
    assert!(home
        .records()
        .load()
        .unwrap()
        .1
        .unwrap()
        .target
        .packages
        .contains_key(STAGED));
    assert!(home.copy(&staged_pin).is_dir());

    catalog_io!(prefetch(install, unapplied, &unapplied_pin)).await;
    assert!(home.copy(&unapplied_pin).is_dir());
    fs::write(home.copy(&pin).join("module.wasm"), b"corrupt").unwrap();
    unapplied_pin
}

/// What the list and the unknown-ability reply say while nothing is installed.
pub(super) struct BuiltinRows {
    listed: Vec<Value>,
    unknown: Vec<Value>,
}

pub(super) async fn builtin_rows(planes: &Planes) -> BuiltinRows {
    let listed = list(planes).await;
    assert!(names(&listed).contains(&"@cortexkit/ability-calendar"));
    BuiltinRows {
        listed,
        unknown: unknown(planes, "@acme/ability-unknown").await,
    }
}

/// Both replies add only the installed root ability to the built-in rows, and
/// neither one reads a package copy.
pub(super) async fn check_list(install: &Loaded, planes: &Planes, before: &BuiltinRows) {
    let mut expected = names(&before.listed);
    expected.push(FIRST_PARTY);
    expected.sort_unstable();
    let mut listed_row = json!({
        "ability":FIRST_PARTY,"title":"Package sample","version":"3.0.0","acts":false,
        "operations":["sample.read"],
        "durable":false,"state":"none",
    });
    let mut unknown_row = json!({
        "ability":FIRST_PARTY,"title":"Package sample","operations":["sample.read"],
        "turned_on":false,
    });
    // The damaged module isn't mentioned in either build: these replies don't check the copy.
    if !HOST_REVIEWED {
        listed_row["unavailable"] = json!(KEYLESS);
        unknown_row["unavailable"] = json!(KEYLESS);
    }
    for (rows, builtins, installed) in [
        (list(planes).await, &before.listed, listed_row),
        (unknown(planes, REMOVED).await, &before.unknown, unknown_row),
    ] {
        assert_eq!(names(&rows), expected);
        let (added, kept): (Vec<_>, Vec<_>) = rows
            .into_iter()
            .partition(|row| row["ability"] == FIRST_PARTY);
        assert_eq!(kept, *builtins);
        assert_eq!(added, [installed]);
    }
    assert_eq!(install.copies.applied_loads.load(Relaxed), 0);
}

/// Turning the damaged ability on fails in both builds, for different reasons:
/// a build that runs installed abilities reads the copy and finds the damage,
/// and any other build refuses before it reads the copy.
pub(super) async fn check_damaged_copy(install: &Loaded, planes: &Planes) {
    let refused = grant(planes, AGENT, FIRST_PARTY, "unused").await;
    let code = if HOST_REVIEWED {
        "ability_copy_invalid"
    } else {
        KEYLESS
    };
    assert_eq!(refused["outcome"], code, "{refused}");
    assert_eq!(
        install.copies.applied_loads.load(Relaxed) > 0,
        HOST_REVIEWED
    );
}

/// Two abilities that don't support this computer.
fn refusal_packages() -> [(Published, Value); 2] {
    let platform = if cfg!(target_os = "linux") {
        "macos"
    } else {
        "linux"
    };
    [FIRST_PARTY, ROOT].map(|name| {
        let mut fixture = calendar_fixture();
        fixture.ability["platforms"] = json!([platform]);
        fixture.ck["body"]["ability"]["platforms"] = json!([platform]);
        publish_fixture(fixture, name, "1.0.0", "inc", true)
    })
}

/// Installs both abilities and turns them on for one agent. The publisher has
/// also revoked the first one, and its module is damaged.
pub(super) async fn prepare_refusals(home: &Home, install: &Loaded) {
    let [(bytes, pin), (other, other_pin)] = refusal_packages();
    let mut route = active(1, "current", &[pin.clone(), other_pin], vec![bytes, other]);
    route.generation["active"]["pinned_status"] =
        json!([{"state":"revoked","name":FIRST_PARTY,"version":"1.0.0"}]);
    run(install, &route, "1").await.unwrap();
    let (mut first_party_row, _) = row(install, AGENT);
    seed(install, first_party_row.clone());
    first_party_row.ability = FIRST_PARTY.into();
    seed(install, first_party_row);
    fs::write(home.copy(&pin).join("module.wasm"), b"corrupt").unwrap();
}

pub(super) async fn check_refusals(install: &Loaded, planes: &Planes) {
    let loads = install.copies.applied_loads.load(Relaxed);
    // Every later reason to refuse is present too, so each reply shows which one comes first.
    let applied = install.applied_snapshot();
    for (name, revoked) in [(FIRST_PARTY, true), (ROOT, false)] {
        let entry = &applied.packages[name];
        assert_eq!(entry.revoked, revoked, "{name}");
        assert_eq!(
            entry.unsupported,
            Some(Unsupported::PlatformUnlisted),
            "{name}"
        );
    }
    let cases = if HOST_REVIEWED {
        [
            (FIRST_PARTY, "ability_version_revoked"),
            (ROOT, "platform_unlisted"),
        ]
    } else {
        [(FIRST_PARTY, KEYLESS), (ROOT, KEYLESS)]
    };
    for (name, code) in cases {
        let before = install.grants.snapshot(AGENT, name).unwrap();
        let saved = before.row.as_ref().expect("the ability is turned on");
        assert_eq!(
            saved.picks.stores,
            [("cap/calendar.read@1".into(), vec!["picked".into()])].into()
        );
        assert_eq!(reply(&invoke(planes, name, true).await)["outcome"], code);
        let refused = grant(planes, AGENT, name, "unused").await;
        let sample = format!("ability_access.grant.{code}");
        cause_samples::sample(&sample, FrameType::Response, &refused);
        assert_eq!(refused["outcome"], code);
        assert_eq!(install.grants.snapshot(AGENT, name).unwrap(), before);
        let listing = list(planes).await;
        assert_eq!(
            listing.iter().find(|row| row["ability"] == name).unwrap()["unavailable"],
            code
        );
        let identity = crate::ability_catalog::reconcile::CatalogIdentity {
            name: name.into(),
            version: "1.0.0".into(),
            incarnation: "inc".into(),
        };
        let _commit = install.serving().unwrap();
        assert_eq!(install.verify_offer(&identity).unwrap_err().code(), code);
    }
    assert_eq!(install.copies.applied_loads.load(Relaxed), loads);
    assert!(install.events.drain_queued_access_changes().is_empty());
    assert!(install.reports.queued().is_empty());
}

/// One program prepares both installations. Each build then opens its own copy
/// of those files.
#[cfg(target_os = "linux")]
pub(super) mod crossing {
    use std::{collections::BTreeSet, path::Path};

    use super::*;

    fn home_in(root: &Path, name: &str) -> Home {
        let mut home = Home::new();
        home.path = root.join(name);
        home
    }

    fn copy_names(pins: &[Value]) -> BTreeSet<String> {
        pins.iter()
            .map(|pin| pin["archive_sha256"].as_str().unwrap().to_owned())
            .collect()
    }

    fn saved_copies(home: &Home) -> BTreeSet<String> {
        fs::read_dir(home.file("packages"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    pub(in super::super) async fn prepare(root: &Path) {
        let home = home_in(root, "list");
        fs::create_dir(&home.path).unwrap();
        prepare_list(&home, &home.load()).await;
        let home = home_in(root, "refusals");
        fs::create_dir(&home.path).unwrap();
        prepare_refusals(&home, &home.load()).await;
    }

    pub(in super::super) async fn check(root: &Path) {
        check_copied_list(&home_in(root, "list")).await;
        check_copied_refusals(&home_in(root, "refusals")).await;
    }

    async fn check_copied_list(home: &Home) {
        let pins = list_packages().map(|(_, pin)| pin);
        let [installed, _, _, downloaded] = &pins;

        // Before this program opens the installation, the files are as the other left them.
        assert_eq!(saved_copies(home), copy_names(&pins));
        assert!(home.copy(downloaded).is_dir());
        assert_eq!(
            fs::read(home.copy(installed).join("module.wasm")).unwrap(),
            b"corrupt"
        );
        let saved = home.records().load().unwrap();
        assert_eq!(saved.0.generation_id.as_deref(), Some("current"));
        assert_eq!(
            saved.0.packages.keys().collect::<Vec<_>>(),
            [DEP, FIRST_PARTY]
        );
        let pending = saved.1.as_ref().unwrap();
        assert_eq!(
            pending.target.packages.keys().collect::<Vec<_>>(),
            [DEP, STAGED, FIRST_PARTY]
        );

        // Startup removes a copy that neither record names, which is only the
        // downloaded one. The ordinary test shows that such a copy isn't listed
        // while it is still on disk.
        let install = home.load();
        assert!(!home.copy(downloaded).exists());
        assert_eq!(saved_copies(home), copy_names(&pins[..3]));
        assert_eq!(home.records().load().unwrap(), saved);
        assert_eq!(*install.applied_snapshot(), saved.0);

        let empty_home = Home::new();
        let empty = empty_home.load();
        let builtins = builtin_rows(&linux_list_planes(&empty_home, &empty)).await;
        let planes = linux_list_planes(home, &install);
        check_list(&install, &planes, &builtins).await;
        check_damaged_copy(&install, &planes).await;
    }

    async fn check_copied_refusals(home: &Home) {
        let pins = refusal_packages().map(|(_, pin)| pin);
        let copies = copy_names(&pins);
        assert_eq!(saved_copies(home), copies);
        assert_eq!(
            fs::read(home.copy(&pins[0]).join("module.wasm")).unwrap(),
            b"corrupt"
        );
        let saved = home.records().load().unwrap();
        assert!(saved.1.is_none());

        let install = home.load();
        assert_eq!(saved_copies(home), copies);
        assert_eq!(home.records().load().unwrap(), saved);
        assert_eq!(*install.applied_snapshot(), saved.0);
        check_refusals(&install, &planes(home, &install)).await;
    }
}
