//! Which name a row of the list shows for its application: one reading of what
//! runs serves every row, and a name counts only from a program that has the
//! signature stored with the row.

use super::*;
use crate::computer_capability::apps::RunningName;
use std::collections::BTreeSet;
use std::sync::{atomic::AtomicBool, Mutex};

#[cfg(windows)]
mod windows;

const TEXT_EDIT: &str = "com.apple.TextEdit";
const PREVIEW: &str = "com.apple.Preview";

/// The running programs: the identity each claims, its name and its signer.
/// Each counts how often its signature is checked.
struct Running {
    readings: AtomicU64,
    programs: Vec<(&'static str, &'static str, Arc<Program>)>,
}

struct Program {
    signer: &'static str,
    checks: AtomicU64,
    /// A check waits until the other end is dropped.
    stalled: Option<Mutex<std::sync::mpsc::Receiver<()>>>,
    /// The next check panics.
    panics: AtomicBool,
}

fn program(signer: &'static str) -> Arc<Program> {
    Arc::new(Program {
        signer,
        checks: AtomicU64::new(0),
        stalled: None,
        panics: AtomicBool::new(false),
    })
}

struct Code(Arc<Program>);
impl AppCode for Code {
    fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
        Err(AppIdentityUnreadable::Unsigned)
    }
    fn satisfies(&self, requirement: &str) -> Result<bool, AppIdentityUnreadable> {
        self.0.checks.fetch_add(1, Ordering::SeqCst);
        if let Some(stalled) = &self.0.stalled {
            let _ = stalled.lock().unwrap().recv();
        }
        if self.0.panics.swap(false, Ordering::SeqCst) {
            panic!("the scripted check of a signature panics");
        }
        Ok(requirement == self.0.signer)
    }
}

impl crate::computer_capability::apps::TargetResolver for Running {
    fn resolve(&self, bundle: &str) -> TargetResolution {
        panic!("the list looked up {bundle} alone")
    }
    fn running_names(
        &self,
        identities: &BTreeSet<String>,
    ) -> Option<BTreeMap<String, RunningName>> {
        self.readings.fetch_add(1, Ordering::SeqCst);
        assert_eq!(identities.iter().collect::<Vec<_>>(), [PREVIEW, TEXT_EDIT]);
        let named = self.programs.iter().map(|(identity, name, program)| {
            let name = RunningName {
                name: (*name).into(),
                code: Arc::new(Code(program.clone())),
            };
            ((*identity).into(), name)
        });
        Some(named.collect())
    }
}

/// The subject and scope labels of each listed row while these programs run.
async fn labels(
    rows: Vec<AgentGrant>,
    programs: Vec<(&'static str, &'static str, Arc<Program>)>,
) -> BTreeMap<String, (String, String)> {
    let (planes, running) = planes_with(rows, programs);
    let labels = listed(&planes).await;
    assert_eq!(running.readings.load(Ordering::SeqCst), 1);
    labels
}

fn planes_with(
    rows: Vec<AgentGrant>,
    programs: Vec<(&'static str, &'static str, Arc<Program>)>,
) -> (Planes, Arc<Running>) {
    let (mut planes, store, _, _) = fixture(rows);
    let running = Arc::new(Running {
        readings: AtomicU64::new(0),
        programs,
    });
    planes.management = Arc::new(
        management::ManagementPlane::new(running.clone()).with_agent_grants(store.clone()),
    );
    (planes, running)
}

async fn listed(planes: &Planes) -> BTreeMap<String, (String, String)> {
    let (kind, listed) = call(planes, aggregator(), LIST, json!({})).await;
    assert_eq!(kind, FrameType::Response);
    let text = |row: &Value, field: &str| row[field].as_str().unwrap().to_owned();
    listed["grants"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            let labels = (text(row, "subject_label"), text(row, "scope_label"));
            (text(row, "id"), labels)
        })
        .collect()
}

fn shown(subject: &str, identity: &str) -> (String, String) {
    (subject.into(), format!("The app {identity}"))
}

#[tokio::test]
async fn one_reading_and_one_check_name_every_row_of_an_application() {
    let mut rows = corpus_rows();
    rows.push(row(
        "grt_06",
        head("agent-other"),
        GrantSubject::App(TEXT_EDIT.into()),
        None,
        "el_6",
    ));
    let text_edit = program("fixture signer");
    let labels = labels(
        rows,
        vec![(TEXT_EDIT, "Text\u{202e}Edit", text_edit.clone())],
    )
    .await;
    assert_eq!(labels["grt_01"], shown("TextEdit", TEXT_EDIT));
    assert_eq!(labels["grt_06"], shown("TextEdit", TEXT_EDIT));
    // It doesn't run, so its identity stays.
    assert_eq!(labels["grt_05"], shown(PREVIEW, PREVIEW));
    assert_eq!(text_edit.checks.load(Ordering::SeqCst), 1);
}

/// Any program can claim another application's identity and call itself what it
/// likes. Its name on that row could make the person keep a permission that they
/// were looking for to withdraw.
#[tokio::test]
async fn a_program_with_another_signature_does_not_name_the_row_it_claims() {
    let mut rows = corpus_rows();
    // The same identity, stored with the signature of the program that runs.
    let mut other = row(
        "grt_06",
        head("agent-other"),
        GrantSubject::App(PREVIEW.into()),
        None,
        "el_6",
    );
    other.designated_requirement = Some("another signer".into());
    rows.push(other);
    let labels = labels(
        rows,
        vec![
            (TEXT_EDIT, "Calculator", program("another signer")),
            (PREVIEW, "Whole computer", program("another signer")),
        ],
    )
    .await;
    assert_eq!(labels["grt_01"], shown(TEXT_EDIT, TEXT_EDIT));
    assert_eq!(labels["grt_05"], shown(PREVIEW, PREVIEW));
    // Even a proven name leaves the scope with the identity.
    assert_eq!(labels["grt_06"], shown("Whole computer", PREVIEW));
}

#[tokio::test]
async fn a_signature_check_that_does_not_finish_costs_a_name_and_not_the_list() {
    let (release, stalled) = std::sync::mpsc::channel();
    let stalled = Arc::new(Program {
        signer: "fixture signer",
        checks: AtomicU64::new(0),
        stalled: Some(Mutex::new(stalled)),
        panics: AtomicBool::new(false),
    });
    let programs = vec![
        (PREVIEW, "Preview", program("fixture signer")),
        (TEXT_EDIT, "TextEdit", stalled),
    ];
    let labels = tokio::time::timeout(HANG_GUARD, labels(corpus_rows(), programs))
        .await
        .expect("the list does not wait for the check");
    assert_eq!(labels["grt_05"], shown("Preview", PREVIEW));
    assert_eq!(labels["grt_01"], shown(TEXT_EDIT, TEXT_EDIT));
    drop(release);
}

/// The apps ask again and again while their Permissions page is open.
#[tokio::test]
async fn a_check_that_hangs_gets_no_second_one_beside_it() {
    let (release, stalled) = std::sync::mpsc::channel();
    let stalled = Arc::new(Program {
        signer: "fixture signer",
        checks: AtomicU64::new(0),
        stalled: Some(Mutex::new(stalled)),
        panics: AtomicBool::new(false),
    });
    let programs = vec![
        (PREVIEW, "Preview", program("fixture signer")),
        (TEXT_EDIT, "TextEdit", stalled.clone()),
    ];
    let (planes, running) = planes_with(corpus_rows(), programs);
    listed(&planes).await;
    for _ in 0..3 {
        let labels = listed(&planes).await;
        assert_eq!(labels["grt_05"], shown(PREVIEW, PREVIEW));
        assert_eq!(labels["grt_01"], shown(TEXT_EDIT, TEXT_EDIT));
    }
    assert_eq!(running.readings.load(Ordering::SeqCst), 1);
    assert_eq!(stalled.checks.load(Ordering::SeqCst), 1);

    // Once the first check has ended, the next list has names again.
    drop(release);
    tokio::time::timeout(HANG_GUARD, async {
        while listed(&planes).await["grt_01"] != shown("TextEdit", TEXT_EDIT) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("a finished check lets the next one start");
}

/// The list ends when the thread that checks has gone, and by then the next one
/// may check again, however the thread ended.
#[tokio::test]
async fn a_check_that_panics_costs_its_own_list_the_name_and_not_the_next_one() {
    let text_edit = program("fixture signer");
    let programs = vec![
        (PREVIEW, "Preview", program("fixture signer")),
        (TEXT_EDIT, "TextEdit", text_edit.clone()),
    ];
    let (planes, running) = planes_with(corpus_rows(), programs);
    for _ in 0..3 {
        text_edit.panics.store(true, Ordering::SeqCst);
        let labels = listed(&planes).await;
        assert_eq!(labels["grt_05"], shown("Preview", PREVIEW));
        assert_eq!(labels["grt_01"], shown(TEXT_EDIT, TEXT_EDIT));

        let labels = listed(&planes).await;
        assert_eq!(labels["grt_01"], shown("TextEdit", TEXT_EDIT));
    }
    assert_eq!(running.readings.load(Ordering::SeqCst), 6);
}
