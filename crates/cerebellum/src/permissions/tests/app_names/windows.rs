use super::*;
use crate::computer_capability::apps::TargetResolver;
use cerebellum_windows::{
    PackageApplicationReadings, PackageApplicationRegistration, PackageRegistrationIdentity,
};
use std::io;
use std::time::Instant;

const FAMILY: &str = "Microsoft.WindowsNotepad_8wekyb3d8bbwe";
const APP: &str = "win-package:Microsoft.WindowsNotepad_8wekyb3d8bbwe!App";
const REQUIREMENT: &str =
    "win-package:Microsoft.WindowsNotepad_8wekyb3d8bbwe!App\npublisher=CN=Microsoft Corporation";
const NAME: &str = "Microsoft.WindowsNotepad";

fn registration() -> PackageApplicationRegistration {
    let before = PackageRegistrationIdentity {
        name: NAME.into(),
        full_name: "Microsoft.WindowsNotepad_11.2400.0.0_x64__8wekyb3d8bbwe".into(),
        family: FAMILY.into(),
        publisher: "CN=Microsoft Corporation".into(),
        signature_kind: 3,
        development_mode: false,
        status_ok: true,
        mutable_path: None,
        external_paths: Vec::new(),
    };
    PackageApplicationRegistration {
        after: before.clone(),
        before,
        application_ids: vec![format!("{FAMILY}!App")],
    }
}

#[derive(Clone, Copy)]
enum RunningState {
    Closed,
    NotProvenClosed,
    Running,
}

struct Names {
    running: RunningState,
    registrations: Mutex<Option<PackageApplicationReadings>>,
    reads: AtomicU64,
    stall: Option<Mutex<std::sync::mpsc::Receiver<()>>>,
}

impl TargetResolver for Names {
    fn resolve(&self, app: &str) -> TargetResolution {
        panic!("the list looked up {app} alone")
    }

    fn windows_permission_running_names(
        &self,
        identities: &BTreeSet<String>,
        _: Instant,
    ) -> Option<(BTreeMap<String, RunningName>, BTreeSet<String>)> {
        assert_eq!(identities.iter().collect::<Vec<_>>(), [APP]);
        let mut names = BTreeMap::new();
        let mut closed = BTreeSet::new();
        match self.running {
            RunningState::Closed => {
                closed.insert(APP.into());
            }
            RunningState::NotProvenClosed => (),
            RunningState::Running => {
                names.insert(
                    APP.into(),
                    RunningName {
                        name: "Notepad (running)".into(),
                        code: Arc::new(Code(program(REQUIREMENT))),
                    },
                );
            }
        }
        Some((names, closed))
    }

    fn windows_permission_registrations(
        &self,
        families: &BTreeSet<String>,
        deadline: Instant,
    ) -> io::Result<PackageApplicationReadings> {
        assert_eq!(families.iter().collect::<Vec<_>>(), [FAMILY]);
        assert!(Instant::now() < deadline);
        self.reads.fetch_add(1, Ordering::SeqCst);
        if let Some(stall) = &self.stall {
            let _ = stall.lock().unwrap().recv();
        }
        Ok(self.registrations.lock().unwrap().take().unwrap())
    }
}

fn registered(
    running: RunningState,
    registrations: Vec<io::Result<PackageApplicationRegistration>>,
    stall: Option<std::sync::mpsc::Receiver<()>>,
) -> (Planes, Arc<Names>) {
    let mut permission = row(
        "grt_01",
        head("agent-alf"),
        GrantSubject::App(APP.into()),
        None,
        "el_1",
    );
    permission.designated_requirement = Some(REQUIREMENT.into());
    let mut second = permission.clone();
    second.id = "grt_02".into();
    second.holder = head("agent-other");
    let (mut planes, store, _, _) = fixture(vec![permission, second]);
    let reader = Arc::new(Names {
        running,
        registrations: Mutex::new(Some(BTreeMap::from([(FAMILY.into(), registrations)]))),
        reads: AtomicU64::new(0),
        stall: stall.map(Mutex::new),
    });
    planes.management =
        Arc::new(management::ManagementPlane::new(reader.clone()).with_agent_grants(store));
    (planes, reader)
}

#[tokio::test]
async fn closed_store_app_uses_its_verified_registered_name_and_keeps_its_full_code() {
    for registered_name in [NAME, "Microsoft.WindowsNOTEPAD"] {
        let mut reading = registration();
        reading.before.name = registered_name.into();
        reading.after = reading.before.clone();
        let (planes, reader) = registered(RunningState::Closed, vec![Ok(reading)], None);
        let labels = listed(&planes).await;
        assert_eq!(labels["grt_01"], shown(registered_name, APP));
        assert_eq!(labels["grt_02"], shown(registered_name, APP));
        assert_eq!(reader.reads.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn running_name_is_first_and_an_app_not_proven_closed_is_not_looked_up() {
    for (running, title) in [
        (RunningState::Running, "Notepad running"),
        (RunningState::NotProvenClosed, APP),
    ] {
        let (planes, reader) = registered(running, vec![Ok(registration())], None);
        assert_eq!(listed(&planes).await["grt_01"], shown(title, APP));
        assert_eq!(reader.reads.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn the_full_code_stays_when_the_registration_does_not_prove_the_app() {
    let unchanged = |change: fn(&mut PackageRegistrationIdentity)| {
        let mut reading = registration();
        change(&mut reading.before);
        reading.after = reading.before.clone();
        reading
    };
    let mut different_app = registration();
    different_app.application_ids[0] = format!("{FAMILY}!AnotherApp");
    let mut shared_package = registration();
    shared_package
        .application_ids
        .push(format!("{FAMILY}!Editor"));
    let mut empty = registration();
    empty.application_ids.clear();
    let mut duplicate_app = registration();
    duplicate_app.application_ids.push(format!("{FAMILY}!App"));
    let mut replaced = registration();
    replaced.after.full_name = "Microsoft.WindowsNotepad_11.2500.0.0_x64__8wekyb3d8bbwe".into();
    for (reason, readings) in [
        ("missing", vec![]),
        (
            "unreadable",
            vec![Err(io::ErrorKind::PermissionDenied.into())],
        ),
        ("removed", vec![Err(io::ErrorKind::NotFound.into())]),
        ("replaced", vec![Ok(replaced)]),
        ("wrong application", vec![Ok(different_app)]),
        ("several apps in the package", vec![Ok(shared_package)]),
        ("no application ID", vec![Ok(empty)]),
        ("duplicate app ID", vec![Ok(duplicate_app)]),
        (
            "ambiguous packages",
            vec![Ok(registration()), Ok(registration())],
        ),
        (
            "unreadable second package",
            vec![
                Ok(registration()),
                Err(io::ErrorKind::PermissionDenied.into()),
            ],
        ),
        (
            "wrong publisher",
            vec![Ok(unchanged(|facts| {
                facts.publisher = "CN=Another Publisher".into()
            }))],
        ),
        (
            "wrong family",
            vec![Ok(unchanged(|facts| {
                facts.family = "Microsoft.WindowsNotepad_different".into()
            }))],
        ),
        (
            "not a Store signature",
            vec![Ok(unchanged(|facts| facts.signature_kind = 4))],
        ),
        (
            "developer mode",
            vec![Ok(unchanged(|facts| facts.development_mode = true))],
        ),
        (
            "bad status",
            vec![Ok(unchanged(|facts| facts.status_ok = false))],
        ),
        (
            "mutable",
            vec![Ok(unchanged(|facts| {
                facts.mutable_path = Some("C:\\Mutable".into())
            }))],
        ),
        (
            "external",
            vec![Ok(unchanged(|facts| {
                facts.external_paths.push("C:\\External".into())
            }))],
        ),
    ] {
        let (planes, reader) = registered(RunningState::Closed, readings, None);
        assert_eq!(listed(&planes).await["grt_01"], shown(APP, APP), "{reason}");
        assert_eq!(reader.reads.load(Ordering::SeqCst), 1, "{reason}");
    }
}

#[tokio::test]
async fn a_registration_that_outlives_the_list_deadline_leaves_the_full_code() {
    let (release, stall) = std::sync::mpsc::channel();
    let (planes, reader) = registered(RunningState::Closed, vec![Ok(registration())], Some(stall));
    let labels = tokio::time::timeout(HANG_GUARD, listed(&planes))
        .await
        .expect("the list must not wait for the registration query");
    assert_eq!(labels["grt_01"], shown(APP, APP));
    assert_eq!(listed(&planes).await["grt_01"], shown(APP, APP));
    assert_eq!(reader.reads.load(Ordering::SeqCst), 1);
    drop(release);
}
