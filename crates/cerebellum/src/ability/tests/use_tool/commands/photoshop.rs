//! The two Photoshop commands against a pretend Photoshop, called the way an
//! agent calls them. The pretend app keeps the promises of the real adapter:
//! it asks before each request and gives up at the request's time limit.

use super::*;
use crate::photoshop_export::command::{
    self, Automation, Ended, Photoshop, RequestError, RequestTime, Surroundings, Why,
};
use cerebellum_ability::{
    app_command::{CommandArgs, PhotoshopFormat},
    package::PHOTOSHOP_EXPORT,
};
use cortexkit_test_support::ScratchDir;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, mpsc as blocking},
    time::{Duration, Instant as Clock},
};
use tokio::sync::Semaphore;

const PLENTY: Duration = HANG_GUARD;
const OPERATIONS: [&str; 2] = ["documents", "export"];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Sent {
    Numbers,
    Current,
    Name(i32),
    Export(i32, PhotoshopFormat),
}
use Sent::{Current, Export, Name, Numbers};

const PNG: PhotoshopFormat = PhotoshopFormat::Png;

/// What the pretend app does with a request it got.
enum Act {
    Answer,
    Fail(Why, Ended),
    /// Never answer, so that the adapter gives up at the time limit.
    Hang,
}

type Hook = Arc<dyn Fn(Sent) -> Act + Send + Sync>;

struct App {
    open: Mutex<Vec<(i32, String)>>,
    front: Mutex<Option<i32>>,
    picture: Vec<u8>,
    /// Why no copy can be selected.
    not_found: Mutex<Option<Why>>,
    /// This copy quit or was replaced.
    gone: AtomicBool,
    /// What macOS says, one per read. The last one stays.
    automation: Mutex<VecDeque<Automation>>,
    state_reads: AtomicUsize,
    /// Takes the place of "5 seconds" and "the last second".
    read_limit: Mutex<Duration>,
    last_look: Duration,
    sent: Mutex<Vec<(Sent, RequestTime)>>,
    folders: Mutex<Vec<PathBuf>>,
    act: Mutex<Option<Hook>>,
}

impl App {
    fn sent(&self) -> Vec<Sent> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .map(|sent| sent.0)
            .collect()
    }

    fn on_request(&self, act: impl Fn(Sent) -> Act + Send + Sync + 'static) {
        *self.act.lock().unwrap() = Some(Arc::new(act));
    }

    fn says(&self, states: impl IntoIterator<Item = Automation>) {
        *self.automation.lock().unwrap() = states.into_iter().collect();
    }

    fn state_reads(&self) -> usize {
        self.state_reads.load(Ordering::SeqCst)
    }

    fn close(&self, document: i32) {
        self.open.lock().unwrap().retain(|(id, _)| *id != document);
    }

    fn name(&self, document: i32) -> Option<String> {
        let open = self.open.lock().unwrap();
        let found = open.iter().find(|(id, _)| *id == document);
        found.map(|(_, name)| name.clone())
    }
}

fn failed(why: Why, ended: Ended) -> RequestError {
    RequestError { why, ended }
}

#[derive(Clone)]
struct Copy(Arc<App>);

impl Copy {
    fn exchange<T>(
        &self,
        request: Sent,
        time: RequestTime,
        before: impl FnOnce() -> bool,
        answer: impl FnOnce(&App) -> Option<T>,
    ) -> Result<T, RequestError> {
        let app = &self.0;
        if app.gone.load(Ordering::SeqCst) {
            return Err(failed(Why::Restarted, Ended::NotSent));
        }
        if !before() {
            return Err(failed(Why::Stopped, Ended::NotSent));
        }
        let now = Clock::now();
        let read_limit = *app.read_limit.lock().unwrap();
        let (end, late) = if time.person_may_be_asked {
            (time.deadline - app.last_look, Why::Expired)
        } else if !matches!(request, Export(..)) && now + read_limit < time.deadline {
            (now + read_limit, Why::Busy)
        } else {
            (time.deadline, Why::Expired)
        };
        if now >= end {
            return Err(failed(Why::Expired, Ended::NotSent));
        }
        app.sent.lock().unwrap().push((request, time));
        let act = app.act.lock().unwrap().clone();
        let act = act.map_or(Act::Answer, |act| act(request));
        match act {
            Act::Fail(why, ended) => return Err(failed(why, ended)),
            Act::Hang => std::thread::sleep(end.saturating_duration_since(Clock::now())),
            Act::Answer if Clock::now() < end => {
                return answer(app).ok_or(failed(Why::DocumentNotOpen, Ended::Replied));
            }
            Act::Answer => {}
        }
        let why = if app.gone.load(Ordering::SeqCst) {
            Why::Restarted
        } else {
            late
        };
        Err(failed(why, Ended::TimedOut))
    }
}

impl Photoshop for Copy {
    fn automation(&self, _: Clock) -> Result<Automation, RequestError> {
        self.0.state_reads.fetch_add(1, Ordering::SeqCst);
        if self.0.gone.load(Ordering::SeqCst) {
            return Err(failed(Why::Restarted, Ended::NotSent));
        }
        let mut states = self.0.automation.lock().unwrap();
        Ok(match states.len() {
            0 | 1 => *states.front().unwrap_or(&Automation::Allowed),
            _ => states.pop_front().unwrap(),
        })
    }

    fn document_numbers(
        &self,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<Vec<i32>, RequestError> {
        self.exchange(Numbers, time, before, |app| {
            Some(app.open.lock().unwrap().iter().map(|(id, _)| *id).collect())
        })
    }

    fn current_document(
        &self,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<Option<i32>, RequestError> {
        self.exchange(Current, time, before, |app| {
            Some(*app.front.lock().unwrap())
        })
    }

    fn document_name(
        &self,
        document: i32,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<String, RequestError> {
        self.exchange(Name(document), time, before, |app| app.name(document))
    }

    fn export(
        &self,
        document: i32,
        format: PhotoshopFormat,
        folder: &Path,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<(), RequestError> {
        self.exchange(
            Export(document, format),
            time,
            || {
                self.0.folders.lock().unwrap().push(folder.to_owned());
                before()
            },
            |app| {
                app.name(document)?;
                std::fs::write(folder.join("export.png"), &app.picture).unwrap();
                Some(())
            },
        )
    }
}

/// Width, height and size of a picture that reached the last step, and the
/// file name it would get.
type Finished = Vec<((u32, u32, u64), String)>;

struct Desk {
    f: Fixture,
    app: Arc<App>,
    person: ScratchDir,
    /// The time each new call gets.
    time: Arc<Mutex<Duration>>,
    entered: Arc<AtomicUsize>,
    finished: Arc<Mutex<Finished>>,
}

fn desk(open: &[(i32, &str)]) -> Desk {
    let person = ScratchDir::new("pretend-photoshop");
    std::fs::create_dir_all(person.join("home/Pictures")).unwrap();
    std::fs::create_dir(person.join("temporary")).unwrap();
    let app = Arc::new(App {
        open: Mutex::new(
            open.iter()
                .map(|(id, name)| (*id, (*name).into()))
                .collect(),
        ),
        front: Mutex::new(open.first().map(|(id, _)| *id)),
        picture: png(3, 2),
        not_found: Mutex::default(),
        gone: AtomicBool::new(false),
        automation: Mutex::default(),
        state_reads: AtomicUsize::new(0),
        read_limit: Mutex::new(PLENTY / 2),
        last_look: Duration::from_millis(100),
        sent: Mutex::default(),
        folders: Mutex::default(),
        act: Mutex::default(),
    });
    let time = Arc::new(Mutex::new(PLENTY));
    let entered = Arc::new(AtomicUsize::new(0));
    let finished = Arc::new(Mutex::new(Finished::new()));
    let surroundings = Surroundings {
        temporary: person.join("temporary"),
        home: person.join("home"),
        turn: Arc::new(Semaphore::new(1)),
        time: PLENTY,
        before_finish: Some(Arc::new({
            let finished = finished.clone();
            let alfonso = person.join("home/Pictures/Alfonso");
            move |picture, name| {
                assert_eq!(entries(&alfonso).len(), 1, "the staged picture");
                finished.lock().unwrap().push((picture, name));
            }
        })),
    };
    #[cfg(app_commands_reviewed)]
    let mail = crate::ability_use::host_command::mail::tests::Fake::default().driver();
    let mut f = rig();
    with_adapter(
        &mut f,
        Arc::new({
            let (app, time, entered) = (app.clone(), time.clone(), entered.clone());
            move |context, args| {
                let copy = Copy(app.clone());
                let find = move |_| match *copy.0.not_found.lock().unwrap() {
                    Some(why) => Err(failed(why, Ended::NotSent)),
                    None => Ok(copy.clone()),
                };
                let time = *time.lock().unwrap();
                entered.fetch_add(1, Ordering::SeqCst);
                match args {
                    CommandArgs::PhotoshopDocuments => Box::pin(async move {
                        Outcome::Photoshop(command::documents(context, time, find).await)
                    }),
                    CommandArgs::PhotoshopExport(export) => {
                        let surroundings = Surroundings {
                            time,
                            ..surroundings.clone()
                        };
                        Box::pin(async move {
                            Outcome::Photoshop(
                                command::export(context, export, surroundings, find).await,
                            )
                        })
                    }
                    #[cfg(app_commands_reviewed)]
                    args => mail(context, args),
                    #[cfg(not(app_commands_reviewed))]
                    _ => panic!("a Photoshop call became a Mail command"),
                }
            }
        }),
    );
    let manifest = crate::ability::host_builtin(PHOTOSHOP_EXPORT)
        .unwrap()
        .manifest;
    seed_builtin(&f, manifest);
    Desk {
        f,
        app,
        person,
        time,
        entered,
        finished,
    }
}

fn png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, width, height);
    encoder.set_color(png::ColorType::Grayscale);
    let mut writer = encoder.write_header().unwrap();
    writer
        .write_image_data(&vec![0; (width * height) as usize])
        .unwrap();
    writer.finish().unwrap();
    bytes
}

fn entries(folder: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect()
}

fn request(action: &str, input: &Value) -> String {
    json!({
        "name": ABILITY_USE,
        "arguments": {"ability": PHOTOSHOP_EXPORT, "action": action, "input": input},
    })
    .to_string()
}

/// The input of `documents`, and of an `export` whose first request reads the
/// document's name.
fn input(action: &str) -> Value {
    match action {
        "documents" => json!({}),
        _ => json!({"document": 1, "format": "png"}),
    }
}

impl Desk {
    fn give(&self, time: Duration) {
        *self.time.lock().unwrap() = time;
    }

    async fn call(&self, action: &str, input: Value) -> Value {
        wire_call(&self.f, request(action, &input)).await.1
    }

    async fn documents(&self) -> Value {
        self.call("documents", json!({})).await["result"].clone()
    }

    /// Start a call and leave it running. Its reply arrives at the receiver.
    async fn start(&self, corr: u64, action: &str) -> mpsc::Receiver<Frame> {
        let entered = self.entered.load(Ordering::SeqCst);
        let (writer, outgoing) = mpsc::channel(8);
        let frame = raw(CHANNEL, corr, request(action, &input(action)));
        crate::handle_frame_for_test(frame, &writer, &self.f.planes)
            .await
            .unwrap();
        until(async || self.entered.load(Ordering::SeqCst) > entered).await;
        outgoing
    }

    /// The outcomes in the journal once `calls` workers have ended.
    async fn outcomes(&self, calls: usize) -> Vec<String> {
        until(async || audit(&self.f).await.len() >= calls).await;
        let rows = audit(&self.f).await;
        assert_eq!(rows.len(), calls);
        let outcome = |row: &Value| row["outcome"].as_str().unwrap().to_owned();
        rows.iter().map(outcome).collect()
    }

    fn alfonso(&self) -> PathBuf {
        self.person.join("home/Pictures/Alfonso")
    }

    fn private_folders(&self) -> Vec<PathBuf> {
        entries(&self.person.join("temporary"))
    }

    /// Hold every export at its request until the returned sender is dropped.
    fn hold_exports(&self) -> (blocking::Receiver<()>, blocking::Sender<()>) {
        let (reached, at_export) = blocking::channel();
        let (release, held) = blocking::channel::<()>();
        let held = Mutex::new(held);
        self.app.on_request(move |sent| {
            if matches!(sent, Export(..)) {
                let _ = reached.send(());
                let _ = held.lock().unwrap().recv_timeout(HANG_GUARD);
            }
            Act::Answer
        });
        (at_export, release)
    }
}

async fn until(done: impl AsyncFn() -> bool) {
    tokio::time::timeout(HANG_GUARD, async {
        while !done().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

/// Wait for a pretend app that runs on another thread.
async fn reached(receiver: blocking::Receiver<()>) -> blocking::Receiver<()> {
    tokio::task::spawn_blocking(move || {
        receiver.recv_timeout(HANG_GUARD).unwrap();
        receiver
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn documents_are_listed_by_number_with_their_own_names() {
    let long = "ä".repeat(300);
    let desk = desk(&[(7, "cover.psd"), (3, &long), (9, "cover.psd")]);
    *desk.app.front.lock().unwrap() = Some(9);
    assert_eq!(
        desk.documents().await,
        json!({"documents": [
            {"id": 7, "name": "cover.psd", "front": false},
            {"id": 3, "name": "ä".repeat(255), "front": false},
            {"id": 9, "name": "cover.psd", "front": true},
        ], "more": false})
    );
    assert_eq!(
        desk.app.sent(),
        [Numbers, Current, Name(7), Name(3), Name(9)]
    );
    assert_eq!(desk.app.state_reads(), 1);
}

#[tokio::test]
async fn at_most_fifty_documents_are_listed_and_a_closed_one_is_not_replaced() {
    let many: Vec<_> = (1..=51).map(|id| (id, "a picture")).collect();
    for (open, listed, more) in [(0, 0, false), (50, 50, false), (51, 50, true)] {
        let desk = desk(&many[..open]);
        let result = desk.documents().await;
        assert_eq!(result["documents"].as_array().unwrap().len(), listed);
        assert_eq!(result["more"], more, "{open} open");
    }

    let desk = desk(&many);
    *desk.app.front.lock().unwrap() = Some(51);
    desk.app.open.lock().unwrap()[1].1 = "the second".into();
    let app = Arc::downgrade(&desk.app);
    desk.app.on_request(move |sent| {
        if sent == Current {
            app.upgrade().unwrap().close(1);
        }
        Act::Answer
    });
    let result = desk.documents().await;
    let documents = result["documents"].as_array().unwrap();
    assert_eq!(documents.len(), 49);
    assert_eq!(result["more"], true);
    assert_eq!(
        documents[0],
        json!({"id": 2, "name": "the second", "front": false})
    );
    assert!(documents.iter().all(|document| document["front"] == false));
    let names: Vec<_> = (1..=50).map(Name).collect();
    assert_eq!(desk.app.sent()[2..], names);
}

#[tokio::test]
async fn an_export_names_its_document_by_number_and_reaches_the_last_step() {
    let desk = desk(&[(4, "cover.psd"), (5, "cover.psd")]);
    let app = Arc::downgrade(&desk.app);
    desk.app.on_request(move |sent| {
        // The person switches to the other document in the middle.
        if sent == Name(5) {
            *app.upgrade().unwrap().front.lock().unwrap() = Some(4);
        }
        Act::Answer
    });
    for (input, first_name) in [
        (json!({"document": 5, "format": "png"}), "cover.png"),
        (
            json!({"document": 5, "format": "png", "name": "a.b"}),
            "a.b.png",
        ),
    ] {
        // Nothing publishes a picture yet, so even a complete one is refused.
        assert_eq!(
            desk.call("export", input).await,
            json!({"outcome": "internal_error"})
        );
        let size = desk.app.picture.len() as u64;
        assert_eq!(
            *desk.finished.lock().unwrap(),
            [((3, 2, size), first_name.to_owned())]
        );
        desk.finished.lock().unwrap().clear();
        assert!(entries(&desk.alfonso()).is_empty());
        assert!(desk.private_folders().is_empty());
    }
    assert_eq!(
        desk.app.sent(),
        [Name(5), Export(5, PNG), Export(5, PNG)],
        "the name is read only if none is given"
    );
}

#[tokio::test]
async fn a_document_that_closes_during_an_export_is_reported() {
    for close_at in [Name(1), Export(1, PNG)] {
        let desk = desk(&[(1, "cover.psd"), (2, "cover.psd")]);
        let app = Arc::downgrade(&desk.app);
        desk.app.on_request(move |sent| {
            if sent == close_at {
                app.upgrade().unwrap().close(1);
            }
            Act::Answer
        });
        assert_eq!(
            desk.call("export", input("export")).await,
            json!({"outcome": "document_not_open"})
        );
        assert_eq!(desk.app.sent().last(), Some(&close_at));
        assert!(desk.private_folders().is_empty());
        assert!(!desk.alfonso().exists());
    }
}

#[tokio::test]
async fn nothing_more_is_sent_or_written_once_the_call_may_not_go_on() {
    let all = [
        ("documents", vec![Numbers, Current, Name(1), Name(2)]),
        ("export", vec![Name(1), Export(1, PNG)]),
    ];
    for (action, requests) in all {
        for (at, last) in requests.iter().enumerate() {
            for (cause, outcome) in [
                ("permission", "withdrawn"),
                ("stop", "cancelled"),
                ("connection", "withdrawn"),
            ] {
                if (action, *last) == ("documents", Name(2)) {
                    continue; // The list is complete by then.
                }
                let desk = desk(&[(1, "cover.psd"), (2, "other.psd")]);
                let planes = desk.f.planes.clone();
                let last = *last;
                desk.app.on_request(move |sent| {
                    if sent == last {
                        match cause {
                            "permission" => {
                                let store = planes.management.ability_grants.as_ref();
                                let revoked = store.unwrap().revoke(AGENT, PHOTOSHOP_EXPORT);
                                revoked.unwrap().unwrap();
                            }
                            "stop" => planes.cancellations.get((CHANNEL, 1, 7)).unwrap().cancel(),
                            _ => drop(planes.routes.remove(CHANNEL, 1).unwrap()),
                        }
                    }
                    Act::Answer
                });
                let _outgoing = desk.start(7, action).await;
                let case = format!("{action}, {cause} at {last:?}");
                assert_eq!(desk.outcomes(1).await, [outcome], "{case}");
                assert_eq!(desk.app.sent(), requests[..=at], "{case}");
                assert!(!desk.alfonso().exists(), "{case}");
                assert!(desk.private_folders().is_empty(), "{case}");
                assert!(desk.finished.lock().unwrap().is_empty(), "{case}");
            }
        }
    }
}

#[tokio::test]
async fn every_request_shares_the_one_time_of_its_call() {
    for (action, requests) in [("documents", 3), ("export", 2)] {
        let desk = desk(&[(1, "cover.psd")]);
        let began = Clock::now();
        desk.call(action, input(action)).await;
        let sent = desk.app.sent.lock().unwrap();
        assert_eq!(sent.len(), requests);
        let deadline = sent[0].1.deadline;
        assert!(deadline > began && deadline <= Clock::now() + PLENTY);
        for (request, time) in &*sent {
            assert_eq!(time.deadline, deadline, "{request:?}");
            assert!(!time.person_may_be_asked, "{request:?}");
        }
    }
}

#[tokio::test]
async fn a_hanging_read_means_busy_and_the_end_of_the_whole_time_expired() {
    let short = Duration::from_millis(250);
    for (action, request) in [
        ("documents", Numbers),
        ("documents", Current),
        ("documents", Name(1)),
        ("export", Name(1)),
        ("export", Export(1, PNG)),
    ] {
        for (read_limit, time, outcome) in [
            (short, PLENTY, "photoshop_busy"),
            (PLENTY, Duration::from_secs(1), "expired"),
        ] {
            if (request, outcome) == (Export(1, PNG), "photoshop_busy") {
                continue; // Only reads have a limit of their own.
            }
            let desk = desk(&[(1, "cover.psd")]);
            *desk.app.read_limit.lock().unwrap() = read_limit;
            desk.give(time);
            desk.app.on_request(move |sent| match sent == request {
                true => Act::Hang,
                false => Act::Answer,
            });
            let reply = desk.call(action, input(action)).await;
            assert_eq!(reply, json!({"outcome": outcome}), "{request:?}");
            assert_eq!(desk.app.sent().last(), Some(&request));
            // Photoshop may still write into the folder it was given.
            let kept = usize::from(matches!(request, Export(..)));
            assert_eq!(desk.private_folders().len(), kept);
            assert!(!desk.alfonso().exists());
        }
    }
}

#[tokio::test]
async fn the_folder_is_removed_unless_photoshop_may_still_be_writing() {
    let number = Why::Failed(Some(-50));
    for (why, ended, reply, kept) in [
        (
            number,
            Ended::Replied,
            json!({"outcome": "photoshop_failed", "error": -50}),
            0,
        ),
        (
            number,
            Ended::SendFailed,
            json!({"outcome": "photoshop_failed", "error": -50}),
            1,
        ),
        (
            Why::Failed(None),
            Ended::Replied,
            json!({"outcome": "photoshop_failed"}),
            0,
        ),
        (
            Why::Busy,
            Ended::Replied,
            json!({"outcome": "photoshop_busy"}),
            0,
        ),
        (
            Why::Restarted,
            Ended::NotSent,
            json!({"outcome": "photoshop_restarted"}),
            0,
        ),
    ] {
        let desk = desk(&[(1, "cover.psd")]);
        desk.app.on_request(move |sent| match sent {
            Export(..) => Act::Fail(why, ended),
            _ => Act::Answer,
        });
        assert_eq!(desk.call("export", input("export")).await, reply);
        assert_eq!(desk.private_folders().len(), kept, "{why:?} {ended:?}");
        assert!(!desk.alfonso().exists());
    }
}

#[tokio::test]
async fn without_exactly_one_verified_copy_nothing_is_asked() {
    for action in OPERATIONS {
        for (why, time, outcome) in [
            (Why::NotRunning, PLENTY, "photoshop_not_running"),
            (Why::SeveralCopies, PLENTY, "photoshop_several_copies"),
            (Why::IdentityRefused, PLENTY, "photoshop_identity_refused"),
            (Why::Failed(None), PLENTY, "photoshop_failed"),
            // The signature check had no time left.
            (Why::IdentityRefused, Duration::ZERO, "expired"),
        ] {
            let desk = desk(&[(1, "cover.psd")]);
            *desk.app.not_found.lock().unwrap() = Some(why);
            desk.give(time);
            let reply = desk.call(action, input(action)).await;
            assert_eq!(reply, json!({"outcome": outcome}), "{why:?}");
            assert_eq!(desk.app.state_reads(), 0);
            assert!(desk.app.sent().is_empty());
        }
    }
}

#[tokio::test]
async fn without_macos_allowing_it_nothing_is_sent() {
    let failed = |number| json!({"outcome": "photoshop_failed", "error": number});
    for action in OPERATIONS {
        for (state, reply) in [
            (
                Automation::Refused,
                json!({"outcome": "automation_permission_required"}),
            ),
            (Automation::Failed(Some(-600)), failed(-600)),
            (
                Automation::Failed(None),
                json!({"outcome": "photoshop_failed"}),
            ),
        ] {
            let desk = desk(&[(1, "cover.psd")]);
            desk.app.says([state]);
            assert_eq!(desk.call(action, input(action)).await, reply);
            assert_eq!(desk.app.state_reads(), 1);
            assert!(desk.app.sent().is_empty(), "{state:?}");
            assert!(desk.private_folders().is_empty());
        }
    }
}

/// `Copy::exchange` treats a request that is still undecided like the real
/// adapter does: no limit for a read, and the last moment is left over.
#[tokio::test]
async fn an_undecided_permission_gives_the_first_request_the_rest_of_the_time() {
    for action in OPERATIONS {
        let desk = desk(&[(1, "cover.psd")]);
        desk.app.says([Automation::Undecided]);
        *desk.app.read_limit.lock().unwrap() = Duration::from_millis(500);
        let first = AtomicBool::new(true);
        desk.app.on_request(move |_| {
            // The person takes longer than a read may usually take.
            if first.swap(false, Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(600));
            }
            Act::Answer
        });
        let reply = desk.call(action, input(action)).await;
        let complete = action == "documents" || !desk.finished.lock().unwrap().is_empty();
        assert!(complete, "{reply}");
        let sent = desk.app.sent.lock().unwrap();
        let asked: Vec<_> = sent
            .iter()
            .map(|(_, time)| time.person_may_be_asked)
            .collect();
        assert!(asked[0]);
        assert!(asked[1..].iter().all(|asked| !asked));
        assert_eq!(desk.app.state_reads(), 1);
    }

    // A second or less is left.
    for action in OPERATIONS {
        let desk = desk(&[(1, "cover.psd")]);
        desk.app.says([Automation::Undecided]);
        desk.give(desk.app.last_look / 2);
        assert_eq!(
            desk.call(action, input(action)).await,
            json!({"outcome": "expired"})
        );
        assert!(desk.app.sent().is_empty());
    }
}

#[tokio::test]
async fn an_answer_or_an_early_error_after_macos_asked_keeps_its_own_code() {
    for action in OPERATIONS {
        for (why, ended, reply) in [
            (
                Why::Failed(Some(-1712)),
                Ended::Replied,
                json!({"outcome": "photoshop_failed", "error": -1712}),
            ),
            (
                Why::Failed(Some(-609)),
                Ended::SendFailed,
                json!({"outcome": "photoshop_failed", "error": -609}),
            ),
            (
                Why::AutomationRefused,
                Ended::SendFailed,
                json!({"outcome": "automation_permission_required"}),
            ),
            (
                Why::Busy,
                Ended::Replied,
                json!({"outcome": "photoshop_busy"}),
            ),
        ] {
            let desk = desk(&[(1, "cover.psd")]);
            desk.app.says([Automation::Undecided, Automation::Allowed]);
            desk.app.on_request(move |_| Act::Fail(why, ended));
            assert_eq!(desk.call(action, input(action)).await, reply);
            assert_eq!(desk.app.state_reads(), 1, "{why:?}");
            assert_eq!(desk.app.sent().len(), 1);
        }
    }
}

#[tokio::test]
async fn silence_after_macos_asked_is_explained_by_one_more_look() {
    let with_name = json!({"document": 1, "format": "png", "name": "cover"});
    for (action, input) in [
        ("documents", json!({})),
        ("export", input("export")),
        ("export", with_name),
    ] {
        for (second, outcome) in [
            (Automation::Allowed, "expired"),
            (Automation::Refused, "automation_permission_required"),
            (Automation::Undecided, "automation_permission_required"),
            (Automation::Failed(None), "automation_permission_required"),
            (
                Automation::Failed(Some(-600)),
                "automation_permission_required",
            ),
        ] {
            let desk = desk(&[(1, "cover.psd")]);
            desk.app.says([Automation::Undecided, second]);
            desk.give(Duration::from_millis(500));
            desk.app.on_request(|_| Act::Hang);
            assert_eq!(
                desk.call(action, input.clone()).await,
                json!({"outcome": outcome}),
                "{second:?}"
            );
            assert_eq!(desk.app.state_reads(), 2);
            assert_eq!(desk.app.sent().len(), 1);
        }
    }
}

#[tokio::test]
async fn photoshop_quitting_wins_over_every_other_reason() {
    for action in OPERATIONS {
        // While macOS asks, and the request then ends in silence.
        let desk = desk(&[(1, "cover.psd")]);
        desk.app.says([Automation::Undecided]);
        desk.give(Duration::from_millis(500));
        let app = Arc::downgrade(&desk.app);
        desk.app.on_request(move |_| {
            app.upgrade().unwrap().gone.store(true, Ordering::SeqCst);
            Act::Hang
        });
        let restarted = json!({"outcome": "photoshop_restarted"});
        assert_eq!(desk.call(action, input(action)).await, restarted);
        assert_eq!(desk.app.sent().len(), 1);

        // Between the request's end and the second look.
        let desk = self::desk(&[(1, "cover.psd")]);
        desk.app.says([Automation::Undecided]);
        let app = Arc::downgrade(&desk.app);
        desk.app.on_request(move |_| {
            app.upgrade().unwrap().gone.store(true, Ordering::SeqCst);
            Act::Fail(Why::Expired, Ended::TimedOut)
        });
        assert_eq!(desk.call(action, input(action)).await, restarted);

        // Between two requests.
        let desk = self::desk(&[(1, "cover.psd")]);
        let app = Arc::downgrade(&desk.app);
        desk.app.on_request(move |_| {
            app.upgrade().unwrap().gone.store(true, Ordering::SeqCst);
            Act::Answer
        });
        assert_eq!(desk.call(action, input(action)).await, restarted);
        assert_eq!(desk.app.sent().len(), 1);
    }
}

#[tokio::test]
async fn a_second_export_waits_and_nothing_else_does() {
    let desk = desk(&[(1, "cover.psd")]);
    let (at_export, release) = desk.hold_exports();
    let mut first = desk.start(7, "export").await;
    let _at_export = reached(at_export).await;
    let mut second = desk.start(8, "export").await;

    // The waiting time counts, and a call that never got the turn asks nothing.
    desk.give(Duration::from_millis(300));
    let mut third = desk.start(9, "export").await;
    assert_eq!(
        receive(&mut third).await.1,
        json!({"outcome": "export_waiting"})
    );
    let one = [Name(1), Export(1, PNG)];
    assert_eq!(desk.app.sent(), one);
    assert_eq!(desk.app.state_reads(), 1);

    desk.give(PLENTY);
    assert_eq!(desk.documents().await["more"], false);
    let listed = [Numbers, Current, Name(1)];
    #[cfg(app_commands_reviewed)]
    {
        seed(&desk.f);
        let (_, reply) = wire_call(&desk.f, command("create_draft", MAIL, "", None)).await;
        assert_eq!(reply["result"]["status"], "created", "{reply}");
    }

    drop(release);
    for outgoing in [&mut first, &mut second] {
        assert_eq!(receive(outgoing).await.1["outcome"], "internal_error");
    }
    assert_eq!(desk.finished.lock().unwrap().len(), 2);
    assert_eq!(desk.app.sent(), [&one[..], &listed, &one].concat());
    let folders = desk.app.folders.lock().unwrap();
    assert_ne!(folders[0], folders[1]);
}

#[cfg(app_commands_reviewed)]
const MAIL: &str = r#"{"from":"From@example.net","to":["test@example.com"],"subject":"private-message-marker","body":"private-body-marker"}"#;

#[tokio::test]
async fn an_export_that_ends_while_it_waits_asks_nothing() {
    for (cause, outcomes) in [
        ("stop", ["cancelled", "internal_error"]),
        // The export that runs has the same permission.
        ("permission", ["withdrawn", "withdrawn"]),
    ] {
        let desk = desk(&[(1, "cover.psd")]);
        let (at_export, release) = desk.hold_exports();
        let _first = desk.start(7, "export").await;
        let _at_export = reached(at_export).await;
        let _second = desk.start(8, "export").await;
        if cause == "stop" {
            let waiting = desk.f.planes.cancellations.get((CHANNEL, 1, 8));
            waiting.unwrap().cancel();
        } else {
            let revoked = desk.f.store().revoke(AGENT, PHOTOSHOP_EXPORT);
            revoked.unwrap().unwrap();
        }
        assert_eq!(desk.outcomes(1).await, outcomes[..1], "{cause}");
        drop(release);
        assert_eq!(desk.outcomes(2).await, outcomes, "{cause}");
        assert_eq!(desk.app.sent(), [Name(1), Export(1, PNG)], "{cause}");
        assert_eq!(desk.app.state_reads(), 1, "{cause}");
    }
}

#[tokio::test]
async fn what_photoshop_does_after_the_time_limit_changes_nothing() {
    let desk = desk(&[(1, "cover.psd")]);
    let (release, stuck) = blocking::channel::<()>();
    let stuck = Mutex::new(Some(stuck));
    let (wrote, written) = blocking::channel();
    let app = Arc::downgrade(&desk.app);
    desk.app.on_request(move |sent| {
        if !matches!(sent, Export(..)) {
            return Act::Answer;
        }
        let Some(stuck) = stuck.lock().unwrap().take() else {
            return Act::Answer;
        };
        // The system call stays blocked, and Photoshop writes its file late.
        let app = app.upgrade().unwrap();
        let folder = app.folders.lock().unwrap()[0].clone();
        let wrote = wrote.clone();
        std::thread::spawn(move || {
            let _ = stuck.recv_timeout(HANG_GUARD);
            std::fs::write(folder.join("export.png"), &app.picture).unwrap();
            let _ = wrote.send(());
        });
        Act::Hang
    });
    desk.give(Duration::from_secs(1));
    assert_eq!(
        desk.call("export", input("export")).await,
        json!({"outcome": "expired"})
    );
    let old = desk.private_folders();
    assert_eq!(old.len(), 1);

    // The system call is still blocked, and the next export has the turn.
    desk.give(PLENTY);
    desk.call("export", input("export")).await;
    assert_eq!(desk.finished.lock().unwrap().len(), 1);
    assert_eq!(desk.private_folders(), old, "the new folder is gone");

    let sent = desk.app.sent();
    drop(release);
    reached(written).await;
    assert_eq!(desk.app.sent(), sent);
    assert_eq!(desk.finished.lock().unwrap().len(), 1);
    assert!(entries(&desk.alfonso()).is_empty());
    assert_eq!(desk.private_folders(), old);
    assert_eq!(desk.outcomes(2).await, ["expired", "internal_error"]);
}

#[tokio::test]
async fn an_earlier_deadline_of_the_call_ends_it_with_the_routes_answer() {
    for (action, outcome) in [
        ("documents", "expired"),
        ("export", "automation_permission_required"),
    ] {
        let desk = desk(&[(1, "cover.psd")]);
        if action == "export" {
            desk.app.says([Automation::Undecided]);
        }
        let (release, held) = blocking::channel::<()>();
        let held = Mutex::new(held);
        // Longer than the adapter would wait, so that the route answers first.
        desk.app.on_request(move |_| {
            let _ = held.lock().unwrap().recv_timeout(HANG_GUARD);
            Act::Hang
        });
        let frame = raw(CHANNEL, 7, request(action, &input(action)));
        let terminal = Arc::new(TerminalArbiter::new(frame.clone()));
        let planes = desk.f.planes.clone();
        let cancellation = planes.cancellations.register((CHANNEL, 1, 7));
        let guard = Arc::new(planes.health.enter_request());
        let (proxy, frames) = mpsc::channel(8);
        let (writer, mut outgoing) = mpsc::channel(8);
        let end = Instant::now() + Duration::from_secs(1);
        let route = tokio::spawn(crate::run_arbitrated_route(
            async move { crate::handle_keyed_tool_request(frame, &proxy, &planes).await },
            frames,
            writer,
            desk.f.planes.clone(),
            cancellation,
            guard,
            terminal,
            end,
            end,
        ));
        let (_, reply) = receive(&mut outgoing).await;
        assert_eq!(reply["outcome"], "action_deadline_exceeded", "{reply}");
        assert_eq!(desk.app.sent.lock().unwrap()[0].1.deadline, end.into_std());
        drop(release);
        assert_eq!(desk.outcomes(1).await, [outcome]);
        assert_eq!(desk.app.sent().len(), 1);
        assert!(outgoing.try_recv().is_err());
        tokio::time::timeout(HANG_GUARD, route)
            .await
            .unwrap()
            .unwrap();
    }
}
