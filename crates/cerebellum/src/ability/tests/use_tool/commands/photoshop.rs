//! The two Photoshop commands against a pretend Photoshop, called the way an
//! agent calls them. The pretend app keeps the promises of the real adapter:
//! it asks before each request and gives up at the request's time limit.

use super::*;
use crate::{
    journal::call_records::{CallRecords, CallState, InMemoryCallRecordStorage, RETENTION},
    photoshop_export::command::{
        self, Automation, Ended, Moment, Photoshop, RequestError, RequestTime, Surroundings, Why,
    },
    TerminalCause,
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
    time::{Duration, Instant as Clock, SystemTime},
};
use tokio::sync::{Notify, Semaphore};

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
type Spoil = fn(&Path);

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
    /// Changes the private folder once the picture is in it.
    spoil: Mutex<Option<Spoil>>,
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
                match format {
                    PhotoshopFormat::Png => {
                        std::fs::write(folder.join("export.png"), &app.picture).unwrap();
                    }
                    PhotoshopFormat::Jpeg { quality } => {
                        jpeg_encoder::Encoder::new_file(folder.join("export.jpg"), quality)
                            .unwrap()
                            .encode(&[0; 6], 3, 2, jpeg_encoder::ColorType::Luma)
                            .unwrap();
                    }
                }
                if let Some(spoil) = *app.spoil.lock().unwrap() {
                    spoil(folder);
                }
                Some(())
            },
        )
    }
}

type Watch = Arc<dyn Fn(Moment) + Send + Sync>;

struct Desk {
    f: Fixture,
    app: Arc<App>,
    person: ScratchDir,
    /// The time each new call gets.
    time: Arc<Mutex<Duration>>,
    entered: Arc<AtomicUsize>,
    /// Looks at every export, and may hold it or let it crash.
    watch: Arc<Mutex<Option<Watch>>>,
    turn: Arc<Semaphore>,
    /// The next worker, or the one that is running, panics.
    lose_worker: Arc<Notify>,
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
        spoil: Mutex::default(),
        act: Mutex::default(),
    });
    let time = Arc::new(Mutex::new(PLENTY));
    let entered = Arc::new(AtomicUsize::new(0));
    let watch = Arc::new(Mutex::new(None::<Watch>));
    let turn = Arc::new(Semaphore::new(1));
    let lose_worker = Arc::new(Notify::new());
    let surroundings = Surroundings {
        temporary: person.join("temporary"),
        home: person.join("home"),
        turn: turn.clone(),
        time: PLENTY,
        watch: Some(Arc::new({
            let watch = watch.clone();
            move |moment| {
                let look = watch.lock().unwrap().clone();
                if let Some(look) = look {
                    look(moment);
                }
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
            let lose_worker = lose_worker.clone();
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
                        let lost = lose_worker.clone();
                        Box::pin(async move {
                            tokio::select! {
                                answer = command::export(context, export, surroundings, find) => {
                                    Outcome::Photoshop(answer)
                                }
                                () = lost.notified() => panic!("the worker is lost"),
                            }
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
        watch,
        turn,
        lose_worker,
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
    keyed_request(action, input, None)
}

fn keyed_request(action: &str, input: &Value, key: Option<&str>) -> String {
    let mut request = json!({
        "name": ABILITY_USE,
        "arguments": {"ability": PHOTOSHOP_EXPORT, "action": action, "input": input},
    });
    if let Some(key) = key {
        request["call_key"] = json!(key);
    }
    request.to_string()
}

/// The whole reply to a refused call, word for word as an agent reads it.
fn refused(action: &str, code: &str) -> Value {
    let message = match (code, action) {
        ("cancelled" | "withdrawn", _) => return json!({"outcome": code}),
        ("photoshop_not_running", _) => "Photoshop isn't open. Open it and the document first.",
        ("photoshop_several_copies", _) => {
            "Two copies of Photoshop are open. Ask the person to close one."
        }
        ("photoshop_identity_refused", _) => {
            "The open Photoshop couldn't be verified as Adobe's, so it wasn't asked. Tell the person."
        }
        ("photoshop_restarted", _) => {
            "Photoshop was closed or restarted. List the documents again."
        }
        ("document_not_open", "export") => {
            "That document isn't open anymore. List the documents again."
        }
        ("photoshop_busy", _) => {
            "Photoshop is busy. It may be showing a dialog. Look at it, then try again."
        }
        ("export_waiting", "export") => "Another export is still running. Try again later.",
        ("expired", "export") => "Photoshop didn't finish in time. No picture was saved. Try again once, then tell the person.",
        ("expired", "documents") => "Photoshop didn't finish in time. Try again once, then tell the person.",
        ("export_several_files", "export") => {
            "This document exports as several files. Use Photoshop's own export instead."
        }
        ("export_too_large", "export") => {
            "The picture is larger than 200 MiB. No picture was saved. Try JPEG, or tell the person."
        }
        ("export_invalid", "export") => {
            "Photoshop didn't produce a usable picture. No picture was saved. Try again once, then tell the person."
        }
        ("photoshop_failed", "export") => "Photoshop couldn't export this document. Look at Photoshop for a message, then try again.",
        ("photoshop_failed", "documents") => "Photoshop couldn't list its open documents. Look at Photoshop for a message, then try again.",
        ("export_names_taken", "export") => {
            "Pictures › Alfonso already has too many pictures with this name. Choose another name."
        }
        ("picture_not_saved", "export") => "The picture couldn't be saved to Pictures › Alfonso. Ask the person to check that folder and the free space.",
        ("automation_permission_required", _) => {
            "Alfonso needs permission to control Photoshop. If macOS asks, choose Allow. Otherwise, check System Settings → Privacy & Security → Automation. If Photoshop is listed under Browser and Computer Use or ck-cerebellum, turn it on."
        }
        _ => panic!("{action} never answers {code}"),
    };
    json!({"outcome": code, "message": message})
}

/// The same for `photoshop_failed`, with the number that came with it.
fn photoshop_failed(action: &str, number: Option<i32>) -> Value {
    let mut reply = refused(action, "photoshop_failed");
    if let Some(number) = number {
        reply["error"] = json!(number);
    }
    reply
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

    async fn keyed(&self, key: &str, action: &str, input: Value) -> Value {
        let request = keyed_request(action, &input, Some(key));
        wire_call(&self.f, request).await.1
    }

    async fn keyed_export(&self, key: &str, input: Value) -> Value {
        self.keyed(key, "export", input).await
    }

    fn turn_on(&self) {
        let builtin = crate::ability::host_builtin(PHOTOSHOP_EXPORT).unwrap();
        seed_builtin(&self.f, builtin.manifest);
    }

    /// The step that turns the ability off, for a hook in the middle of a call.
    fn turns_off(&self) -> impl Fn() + Send + Sync + 'static {
        let store = Arc::clone(self.f.planes.management.ability_grants.as_ref().unwrap());
        move || {
            store.revoke(AGENT, PHOTOSHOP_EXPORT).unwrap().unwrap();
        }
    }

    /// Run `step` once the next call's journal entry is written.
    fn once_journaled(&mut self, step: impl Fn() + Send + Sync + 'static) {
        Arc::get_mut(&mut self.f.planes.management)
            .unwrap()
            .ability_access_fixture
            .audit_written = Some(Box::new(step));
    }

    /// Run `step` once, when the next answer already waits to be sent.
    fn before_the_next_answer(&self, step: impl Fn() + Send + Sync + 'static) {
        let step = Mutex::new(Some(step));
        let deadlines = &self.f.planes.egress_deadlines;
        *deadlines.stored_test_barrier.lock().unwrap() = Some(Arc::new(move |_| {
            if let Some(step) = step.lock().unwrap().take() {
                step();
            }
            Box::pin(async {})
        }));
    }

    /// Start a call and leave it running. Its reply arrives at the receiver.
    async fn start(&self, corr: u64, action: &str) -> mpsc::Receiver<Frame> {
        self.start_keyed(corr, action, None).await
    }

    async fn start_keyed(
        &self,
        corr: u64,
        action: &str,
        key: Option<&str>,
    ) -> mpsc::Receiver<Frame> {
        let entered = self.entered.load(Ordering::SeqCst);
        let (writer, outgoing) = mpsc::channel(8);
        let frame = raw(CHANNEL, corr, keyed_request(action, &input(action), key));
        crate::handle_frame_for_test(frame, &writer, &self.f.planes)
            .await
            .unwrap();
        until(async || self.entered.load(Ordering::SeqCst) > entered).await;
        outgoing
    }

    /// Start a call that has its own, earlier deadline. The task ends when the
    /// call and its worker have.
    fn start_until(
        &self,
        action: &str,
        end: Instant,
    ) -> (mpsc::Receiver<Frame>, tokio::task::JoinHandle<()>) {
        let frame = raw(CHANNEL, 7, request(action, &input(action)));
        let terminal = Arc::new(TerminalArbiter::new(frame.clone()));
        let planes = self.f.planes.clone();
        let cancellation = planes.cancellations.register((CHANNEL, 1, 7));
        let guard = Arc::new(planes.health.enter_request());
        let (proxy, frames) = mpsc::channel(8);
        let (writer, outgoing) = mpsc::channel(8);
        let route = tokio::spawn(crate::run_arbitrated_route(
            async move { crate::handle_keyed_tool_request(frame, &proxy, &planes).await },
            frames,
            writer,
            self.f.planes.clone(),
            cancellation,
            guard,
            terminal,
            end,
            end,
        ));
        (outgoing, route)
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

    /// The names in Pictures › Alfonso, the staging files included.
    fn pictures(&self) -> Vec<String> {
        if !self.alfonso().exists() {
            return Vec::new();
        }
        let mut names: Vec<_> = entries(&self.alfonso())
            .iter()
            .map(|path| path.file_name().unwrap().to_str().unwrap().to_owned())
            .collect();
        names.sort();
        names
    }

    /// The `result` of an export that saved the test picture under this name.
    fn saved(&self, name: &str) -> Value {
        let file = self.alfonso().join(name);
        assert_eq!(std::fs::read(&file).unwrap(), self.app.picture);
        json!({"file": file, "width": 3, "height": 2, "bytes": self.app.picture.len()})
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

    fn watch(&self, look: impl Fn(Moment) + Send + Sync + 'static) {
        *self.watch.lock().unwrap() = Some(Arc::new(look));
    }

    /// Hold the next export at this moment until the returned sender is
    /// dropped.
    fn hold_at(&self, moment: Moment) -> (blocking::Receiver<()>, blocking::Sender<()>) {
        let (reached, at_moment) = blocking::channel();
        let (release, held) = blocking::channel::<()>();
        let held = Mutex::new(Some(held));
        self.watch(move |now| {
            if now == moment {
                if let Some(held) = held.lock().unwrap().take() {
                    let _ = reached.send(());
                    let _ = held.recv_timeout(HANG_GUARD);
                }
            }
        });
        (at_moment, release)
    }

    /// End the running call 7. `time` waits for the end of the export's time.
    async fn end(&self, cause: &str) {
        let planes = &self.f.planes;
        match cause {
            "permission" => {
                let revoked = self.f.store().revoke(AGENT, PHOTOSHOP_EXPORT);
                revoked.unwrap().unwrap();
            }
            "stop" => planes.cancellations.get((CHANNEL, 1, 7)).unwrap().cancel(),
            "connection" => {
                drop(planes.routes.remove(CHANNEL, 1).unwrap());
                planes.cancellations.cancel_route(CHANNEL, 1);
            }
            "time" => {
                let deadline = self.app.sent.lock().unwrap()[0].1.deadline;
                tokio::time::sleep_until(deadline.into()).await;
            }
            _ => panic!("{cause}"),
        }
    }

    /// Wait until no export is doing file work.
    async fn file_work_ended(&self) {
        until(async || self.turn.available_permits() == 1).await;
    }

    /// Keep the call records in the returned storage.
    fn keep_records(&mut self) -> InMemoryCallRecordStorage {
        let storage = InMemoryCallRecordStorage::new();
        self.open_records(&storage, crate::wall_clock_ms());
        storage
    }

    fn open_records(&mut self, storage: &InMemoryCallRecordStorage, now_ms: u64) {
        let records = CallRecords::open(Box::new(storage.clone()), now_ms);
        self.f.planes.calls = Arc::new(records);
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
async fn an_export_names_its_document_by_number_and_answers_with_the_saved_file() {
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
        let reply = desk.call("export", input).await;
        assert_eq!(reply["result"], desk.saved(first_name), "{reply}");
        assert!(reply.get("effect_status").is_none());
        assert!(desk.private_folders().is_empty());
    }
    assert_eq!(
        desk.app.sent(),
        [Name(5), Export(5, PNG), Export(5, PNG)],
        "the name is read only if none is given"
    );
    assert_eq!(desk.pictures(), ["a.b.png", "cover.png"]);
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
            refused("export", "document_not_open")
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
            assert_eq!(reply, refused(action, outcome), "{request:?}");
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
            photoshop_failed("export", Some(-50)),
            0,
        ),
        (
            number,
            Ended::SendFailed,
            photoshop_failed("export", Some(-50)),
            1,
        ),
        (
            Why::Failed(None),
            Ended::Replied,
            photoshop_failed("export", None),
            0,
        ),
        (
            Why::Busy,
            Ended::Replied,
            refused("export", "photoshop_busy"),
            0,
        ),
        (
            Why::Restarted,
            Ended::NotSent,
            refused("export", "photoshop_restarted"),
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
async fn a_picture_that_cannot_be_used_or_saved_is_refused_in_plain_words() {
    let in_folder: [(&str, Spoil); 3] = [
        ("export_several_files", |folder| {
            std::fs::write(folder.join("export-2.png"), "a slice").unwrap();
        }),
        ("export_too_large", |folder| {
            let picture = std::fs::File::create(folder.join("export.png")).unwrap();
            picture.set_len(200 * 1024 * 1024 + 1).unwrap();
        }),
        ("export_invalid", |folder| {
            std::fs::write(folder.join("export.png"), "not a picture").unwrap();
        }),
    ];
    for (code, spoil) in in_folder {
        let desk = desk(&[(1, "cover.psd")]);
        *desk.app.spoil.lock().unwrap() = Some(spoil);
        let reply = desk.call("export", input("export")).await;
        assert_eq!(reply, refused("export", code));
        assert!(!desk.alfonso().exists(), "{code}");
    }

    let taken = desk(&[(1, "cover.psd")]);
    std::fs::create_dir(taken.alfonso()).unwrap();
    std::fs::write(taken.alfonso().join("cover.png"), "old").unwrap();
    for number in 2..=99 {
        std::fs::write(taken.alfonso().join(format!("cover {number}.png")), "old").unwrap();
    }
    let reply = taken.call("export", input("export")).await;
    assert_eq!(reply, refused("export", "export_names_taken"));
    assert_eq!(taken.pictures().len(), 99, "no staging file is left");

    let blocked = desk(&[(1, "cover.psd")]);
    std::fs::write(blocked.alfonso(), "a file, not a folder").unwrap();
    let reply = blocked.call("export", input("export")).await;
    assert_eq!(reply, refused("export", "picture_not_saved"));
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
            assert_eq!(reply, refused(action, outcome), "{why:?}");
            assert_eq!(desk.app.state_reads(), 0);
            assert!(desk.app.sent().is_empty());
        }
    }
}

#[tokio::test]
async fn without_macos_allowing_it_nothing_is_sent() {
    for action in OPERATIONS {
        for (state, reply) in [
            (
                Automation::Refused,
                refused(action, "automation_permission_required"),
            ),
            (
                Automation::Failed(Some(-600)),
                photoshop_failed(action, Some(-600)),
            ),
            (Automation::Failed(None), photoshop_failed(action, None)),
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
        assert!(reply.get("result").is_some(), "{reply}");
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
            refused(action, "expired")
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
                photoshop_failed(action, Some(-1712)),
            ),
            (
                Why::Failed(Some(-609)),
                Ended::SendFailed,
                photoshop_failed(action, Some(-609)),
            ),
            (
                Why::AutomationRefused,
                Ended::SendFailed,
                refused(action, "automation_permission_required"),
            ),
            (Why::Busy, Ended::Replied, refused(action, "photoshop_busy")),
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
                refused(action, outcome),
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
        let restarted = refused(action, "photoshop_restarted");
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
        refused("export", "export_waiting")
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
    for (outgoing, name) in [(&mut first, "cover.png"), (&mut second, "cover 2.png")] {
        assert_eq!(receive(outgoing).await.1["result"], desk.saved(name));
    }
    assert_eq!(desk.app.sent(), [&one[..], &listed, &one].concat());
    let folders = desk.app.folders.lock().unwrap();
    assert_ne!(folders[0], folders[1]);
}

#[cfg(app_commands_reviewed)]
const MAIL: &str = r#"{"from":"From@example.net","to":["test@example.com"],"subject":"private-message-marker","body":"private-body-marker"}"#;

#[tokio::test]
async fn an_export_that_ends_while_it_waits_asks_nothing() {
    for (cause, outcomes) in [
        ("stop", ["cancelled", "ok"]),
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
        refused("export", "expired")
    );
    let old = desk.private_folders();
    assert_eq!(old.len(), 1);

    // The system call is still blocked, and the next export has the turn.
    desk.give(PLENTY);
    let reply = desk.call("export", input("export")).await;
    assert_eq!(reply["result"], desk.saved("cover.png"));
    assert_eq!(desk.private_folders(), old, "the new folder is gone");

    let sent = desk.app.sent();
    drop(release);
    reached(written).await;
    assert_eq!(desk.app.sent(), sent);
    assert_eq!(desk.pictures(), ["cover.png"]);
    assert_eq!(desk.private_folders(), old);
    assert_eq!(desk.outcomes(2).await, ["expired", "ok"]);

    // The next export after an hour removes the folder and doesn't use it.
    set_old(&old[0].join("export.png"));
    set_old(&old[0]);
    desk.call("export", input("export")).await;
    assert!(desk.private_folders().is_empty());
    assert_eq!(desk.pictures(), ["cover 2.png", "cover.png"]);
}

fn set_old(path: &Path) {
    let before = SystemTime::now() - Duration::from_secs(3601);
    std::fs::File::open(path)
        .unwrap()
        .set_modified(before)
        .unwrap();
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
        let end = Instant::now() + Duration::from_secs(1);
        let (mut outgoing, route) = desk.start_until(action, end);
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

/// The route's own answer to a call that was ended after its gate. Nobody can
/// receive it on a closed connection, so there only the call record has it.
async fn answered_as_unknown(desk: &Desk, cause: &str, outgoing: &mut mpsc::Receiver<Frame>) {
    if cause != "connection" {
        let reply = receive(outgoing).await.1;
        assert_eq!(reply["outcome"], "dispatch_outcome_unknown", "{reply}");
    }
    until(async || snapshot(&desk.f, "ended").state == CallState::Unknown).await;
}

/// The call has ended completely, and sent nothing more.
async fn no_answer(outgoing: &mut mpsc::Receiver<Frame>) {
    let ended = tokio::time::timeout(HANG_GUARD, outgoing.recv()).await;
    assert!(ended.unwrap().is_none());
}

/// While an export has no more to ask Photoshop for, but hasn't committed.
#[tokio::test]
async fn what_ends_the_call_before_the_gate_leaves_nothing_in_pictures() {
    for moment in [Moment::BeforeBlock, Moment::Staged] {
        for (cause, outcome) in [
            ("permission", "withdrawn"),
            ("time", "expired"),
            ("stop", "cancelled"),
            ("connection", "withdrawn"),
        ] {
            let desk = desk(&[(1, "cover.psd")]);
            if cause == "time" {
                desk.give(Duration::from_secs(2));
            }
            let (at_moment, release) = desk.hold_at(moment.clone());
            let mut outgoing = desk.start_keyed(7, "export", Some("early")).await;
            reached(at_moment).await;
            assert_eq!(desk.pictures().len(), 1, "the staging file");
            desk.end(cause).await;
            drop(release);

            let case = format!("{cause} at {moment:?}");
            if cause == "connection" {
                no_answer(&mut outgoing).await;
            } else {
                let reply = receive(&mut outgoing).await.1;
                assert_eq!(reply, refused("export", outcome), "{case}");
                assert_eq!(snapshot(&desk.f, "early").state, CallState::Refused);
            }
            assert_eq!(desk.outcomes(1).await, [outcome], "{case}");
            assert_eq!(desk.pictures(), [""; 0], "{case}");
        }
    }
}

#[tokio::test]
async fn between_gate_and_mark_only_a_withdrawal_or_the_time_prevents_the_picture() {
    for (cause, outcome) in [("permission", "withdrawn"), ("time", "expired")] {
        let desk = desk(&[(1, "cover.psd")]);
        if cause == "time" {
            desk.give(Duration::from_secs(2));
        }
        let (at_gate, release) = desk.hold_at(Moment::GateTaken);
        let mut outgoing = desk.start(7, "export").await;
        reached(at_gate).await;
        desk.end(cause).await;
        drop(release);
        let reply = receive(&mut outgoing).await.1;
        assert_eq!(reply, refused("export", outcome));
        assert_eq!(desk.pictures(), [""; 0], "{cause}");
        assert_eq!(desk.outcomes(1).await, [outcome]);
    }

    for cause in ["stop", "connection"] {
        let desk = desk(&[(1, "cover.psd")]);
        let (at_gate, release) = desk.hold_at(Moment::GateTaken);
        let mut outgoing = desk.start_keyed(7, "export", Some("ended")).await;
        reached(at_gate).await;
        desk.end(cause).await;
        // The route doesn't wait for the worker.
        answered_as_unknown(&desk, cause, &mut outgoing).await;
        assert_eq!(desk.pictures().len(), 1, "the staging file");
        drop(release);
        assert_eq!(desk.outcomes(1).await, ["ok"], "{cause}");
        desk.saved("cover.png");
        assert_eq!(desk.pictures(), ["cover.png"], "{cause}");
        no_answer(&mut outgoing).await;
        assert_eq!(snapshot(&desk.f, "ended").state, CallState::Unknown);
    }
}

#[tokio::test]
async fn after_the_mark_the_picture_is_published_whatever_ends_the_call() {
    for moment in [Moment::Marked, Moment::Renaming("cover 2.png".into())] {
        for cause in ["permission", "time", "stop", "connection"] {
            let desk = desk(&[(1, "cover.psd")]);
            std::fs::create_dir(desk.alfonso()).unwrap();
            std::fs::write(desk.alfonso().join("cover.png"), "old").unwrap();
            if cause == "time" {
                desk.give(Duration::from_secs(2));
            }
            let (at_moment, release) = desk.hold_at(moment.clone());
            let mut outgoing = desk.start_keyed(7, "export", Some("ended")).await;
            reached(at_moment).await;
            desk.end(cause).await;
            let case = format!("{cause} at {moment:?}");
            if matches!(cause, "stop" | "connection") {
                answered_as_unknown(&desk, cause, &mut outgoing).await;
                drop(release);
            } else {
                drop(release);
                let reply = receive(&mut outgoing).await.1;
                assert_eq!(reply["result"], desk.saved("cover 2.png"), "{case}");
            }
            assert_eq!(desk.outcomes(1).await, ["ok"], "{case}");
            desk.saved("cover 2.png");
            assert_eq!(desk.pictures(), ["cover 2.png", "cover.png"], "{case}");
            let old = std::fs::read(desk.alfonso().join("cover.png")).unwrap();
            assert_eq!(old, b"old", "{case}");
            no_answer(&mut outgoing).await;
        }
    }
}

#[tokio::test]
async fn the_calls_own_deadline_after_the_gate_is_answered_by_the_route() {
    for (moment, outcome, pictures) in [
        (Moment::GateTaken, "expired", &[][..]),
        (Moment::Marked, "ok", &["cover.png"][..]),
    ] {
        let desk = desk(&[(1, "cover.psd")]);
        let (at_moment, release) = desk.hold_at(moment);
        let end = Instant::now() + Duration::from_secs(2);
        let (mut outgoing, route) = desk.start_until("export", end);
        reached(at_moment).await;
        let reply = receive(&mut outgoing).await.1;
        assert_eq!(reply["outcome"], "dispatch_outcome_unknown", "{reply}");
        drop(release);
        assert_eq!(desk.outcomes(1).await, [outcome]);
        assert_eq!(desk.pictures(), pictures);
        assert!(outgoing.try_recv().is_err());
        tokio::time::timeout(HANG_GUARD, route)
            .await
            .unwrap()
            .unwrap();
    }
}

fn uncertain() -> Value {
    json!({
        "result": {"status": "uncertain"},
        "effect_status": "effect_indeterminate",
        "message": "The picture may be in Pictures › Alfonso. Look there before exporting again.",
    })
}

/// A successful reply without the members that name the ability.
fn without_ability(mut reply: Value) -> Value {
    for member in ["ability", "version", "action"] {
        reply.as_object_mut().unwrap().remove(member);
    }
    reply
}

#[tokio::test]
async fn a_lost_worker_leaves_no_mark_or_an_uncertain_answer() {
    let mut uncertain = uncertain();
    uncertain["recorded"] = json!(false);
    let refused = json!({"outcome": "internal_error"});
    for (moment, expected, pictures) in [
        (Moment::Staged, &refused, &[][..]),
        (Moment::GateTaken, &refused, &[][..]),
        (Moment::Marked, &uncertain, &["cover.png"][..]),
    ] {
        let desk = desk(&[(1, "cover.psd")]);
        let (at_moment, release) = desk.hold_at(moment.clone());
        let mut outgoing = desk.start(7, "export").await;
        reached(at_moment).await;
        desk.lose_worker.notify_one();
        // The answer comes while the file work is still held.
        let reply = without_ability(receive(&mut outgoing).await.1);
        assert_eq!(reply, *expected, "{moment:?}");
        assert_eq!(desk.turn.available_permits(), 0);
        drop(release);
        desk.file_work_ended().await;
        assert_eq!(desk.pictures(), pictures, "{moment:?}");
        assert!(audit(&desk.f).await.is_empty());
    }
}

#[tokio::test]
async fn after_a_lost_worker_photoshop_is_asked_nothing_more() {
    let desk = desk(&[(1, "cover.psd")]);
    let (wait, held) = blocking::channel::<()>();
    let (asked, name_asked) = blocking::channel();
    let held = Mutex::new(held);
    desk.app.on_request(move |_| {
        let _ = asked.send(());
        let _ = held.lock().unwrap().recv_timeout(HANG_GUARD);
        Act::Answer
    });
    let mut outgoing = desk.start(7, "export").await;
    reached(name_asked).await;
    desk.lose_worker.notify_one();
    let reply = receive(&mut outgoing).await.1;
    assert_eq!(reply, json!({"outcome": "internal_error"}));
    drop(wait);
    desk.file_work_ended().await;
    assert_eq!(desk.app.sent(), [Name(1)]);
}

#[tokio::test]
async fn lost_file_work_is_uncertain_only_after_the_mark() {
    let refused = json!({"outcome": "internal_error"});
    for (moment, expected, outcome) in [
        (Moment::BeforeBlock, &refused, "internal_error"),
        (Moment::GateTaken, &refused, "internal_error"),
        (Moment::Marked, &uncertain(), "uncertain"),
        (
            Moment::Renaming("cover.png".into()),
            &uncertain(),
            "uncertain",
        ),
    ] {
        let desk = desk(&[(1, "cover.psd")]);
        let crash_at = moment.clone();
        desk.watch(move |now| assert_ne!(now, crash_at, "the file work is lost"));
        let reply = desk.call("export", input("export")).await;
        assert_eq!(without_ability(reply), *expected, "{moment:?}");
        assert_eq!(desk.outcomes(1).await, [outcome], "{moment:?}");
        assert_eq!(desk.pictures(), [""; 0], "{moment:?}");

        // The turn was given back.
        desk.watch(|_| {});
        let reply = desk.call("export", input("export")).await;
        assert_eq!(reply["result"], desk.saved("cover.png"));
    }
}

#[cfg(app_commands_reviewed)]
#[tokio::test]
async fn a_lost_mail_worker_keeps_its_answers() {
    for (marked, expected) in [
        (false, json!({"outcome": "internal_error"})),
        (
            true,
            json!({
                "result": {"status": "uncertain"},
                "effect_status": "effect_indeterminate",
                "recorded": false,
            }),
        ),
    ] {
        let mut f = rig();
        seed(&f);
        let adapter: TestAdapter = Arc::new(move |context, _| {
            if marked {
                assert!(context.terminal.gate.begin_mutation());
                context.terminal.witness.mark_committed();
            }
            panic!("the worker is lost")
        });
        with_adapter(&mut f, adapter);
        let (_, reply) = wire_call(&f, command("create_draft", MAIL, "", None)).await;
        assert_eq!(without_ability(reply), expected);
    }
}

#[tokio::test]
async fn a_repeated_key_never_exports_twice_while_its_answer_is_kept() {
    let desk = desk(&[(1, "cover.psd")]);
    let (at_block, release) = desk.hold_at(Moment::BeforeBlock);
    let mut outgoing = desk.start_keyed(7, "export", Some("once")).await;
    reached(at_block).await;
    let again = raw(
        CHANNEL,
        8,
        keyed_request("export", &input("export"), Some("once")),
    );
    let (_, reply) = exchange(&desk.f, again).await;
    assert_eq!(reply["code"], "call_in_flight", "{reply}");
    drop(release);
    let first = receive(&mut outgoing).await.1;
    assert_eq!(first["result"], desk.saved("cover.png"));
    assert_eq!(desk.keyed_export("once", input("export")).await, first);

    // The permission ended, but the agent still learns where the picture is.
    // Otherwise it could export it again after the person allows this again.
    desk.end("permission").await;
    assert_eq!(desk.keyed_export("once", input("export")).await, first);
    desk.turn_on();
    assert_eq!(desk.keyed_export("once", input("export")).await, first);
    assert_eq!(desk.pictures(), ["cover.png"]);

    // Without a key, each call is an export of its own.
    for name in ["cover 2.png", "cover 3.png"] {
        let reply = desk.call("export", input("export")).await;
        assert_eq!(reply["result"], desk.saved(name));
    }
}

/// What the agent gets instead of the names once the permission has ended.
fn assert_names_withheld(reply: &Value) {
    assert_eq!(reply["outcome"], "ability_grant_required", "{reply}");
    assert!(!reply.to_string().contains("cover"), "{reply}");
    assert!(reply.get("result").is_none(), "{reply}");
}

/// The names of the open documents are read from Photoshop, so they don't leave
/// after the permission ended, unlike the answer of an export.
#[tokio::test]
async fn document_names_are_withheld_when_the_permission_ends_before_they_are_sent() {
    // The journal names the refusal if the permission had ended by then.
    for (moment, journaled) in [
        ("last request", "ability_grant_required"),
        ("journal entry", "ok"),
        ("waiting answer", "ok"),
    ] {
        let mut desk = desk(&[(1, "cover.psd")]);
        let turn_off = desk.turns_off();
        match moment {
            "last request" => desk.app.on_request(move |sent| {
                if matches!(sent, Name(_)) {
                    turn_off();
                }
                Act::Answer
            }),
            "journal entry" => {
                let once = std::sync::Once::new();
                desk.once_journaled(move || once.call_once(&turn_off));
            }
            _ => desk.before_the_next_answer(turn_off),
        }
        let list = || desk.keyed("list", "documents", json!({}));
        assert_names_withheld(&list().await);
        assert_eq!(desk.outcomes(1).await, [journaled], "{moment}");

        // Neither a repeat nor turning the ability on again brings them back.
        crate::call_record_supervisor::settled_in_order(&desk.f.planes).await;
        assert_names_withheld(&list().await);
        desk.turn_on();
        assert_names_withheld(&list().await);
        assert_eq!(desk.outcomes(1).await.len(), 1, "{moment}");
    }
}

#[tokio::test]
async fn a_repeated_list_of_documents_is_withheld_once_the_permission_ended() {
    for waiting in [false, true] {
        let desk = desk(&[(1, "cover.psd")]);
        let list = || desk.keyed("list", "documents", json!({}));
        let first = list().await;
        assert_eq!(first["result"]["documents"][0]["name"], "cover.psd");
        assert_eq!(list().await, first);
        if waiting {
            desk.before_the_next_answer(desk.turns_off());
        } else {
            desk.turns_off()();
        }
        assert_names_withheld(&list().await);
        desk.turn_on();
        assert_names_withheld(&list().await);
        assert_eq!(desk.outcomes(1).await, ["ok"]);
    }
}

/// The picture is saved by then. Without the answer, the agent would think it
/// isn't and export it again.
#[tokio::test]
async fn an_export_is_answered_although_the_permission_ended_after_the_picture_was_saved() {
    let mut desk = desk(&[(1, "cover.psd")]);
    let turn_off = desk.turns_off();
    desk.once_journaled(turn_off);
    let reply = desk.keyed_export("once", input("export")).await;
    let current = desk.f.store().snapshot(AGENT, PHOTOSHOP_EXPORT).unwrap();
    assert!(current.row.is_none(), "it ended before the answer");
    assert_eq!(reply["result"], desk.saved("cover.png"));
    assert_eq!(desk.outcomes(1).await, ["ok"]);
    assert_eq!(desk.keyed_export("once", input("export")).await, reply);
}

#[tokio::test]
async fn after_a_restart_a_repeated_key_reports_its_record_until_that_ages_out() {
    let open = [(1, "cover.psd")];
    let mut first = desk(&open);
    let records = first.keep_records();
    let reply = first.keyed_export("saved", input("export")).await;
    assert_eq!(reply["result"], first.saved("cover.png"));
    let closed = json!({"document": 9, "format": "png"});
    let reply = first.keyed_export("refused", closed.clone()).await;
    assert_eq!(reply["outcome"], "document_not_open");
    first.watch(|now| assert_ne!(now, Moment::Marked, "the file work is lost"));
    let reply = first.keyed_export("uncertain", input("export")).await;
    assert_eq!(reply["result"]["status"], "uncertain");
    // As if the host were lost after the mark: nothing records an outcome.
    let (at_mark, release) = first.hold_at(Moment::Marked);
    let _outgoing = first.start_keyed(7, "export", Some("held")).await;
    reached(at_mark).await;

    let mut second = desk(&open);
    second.open_records(&records, crate::wall_clock_ms());
    for (key, input, code) in [
        ("saved", input("export"), "call_result_not_retained"),
        ("refused", closed, "call_result_not_retained"),
        ("uncertain", input("export"), "call_outcome_unknown"),
        ("held", input("export"), "call_outcome_unknown"),
    ] {
        let reply = second.keyed_export(key, input).await;
        assert_eq!(reply["code"], code, "{key}: {reply}");
    }
    assert!(second.app.sent().is_empty());
    assert_eq!(second.pictures(), [""; 0]);

    let aged_out = crate::wall_clock_ms() + RETENTION.as_millis() as u64 + 1;
    second.open_records(&records, aged_out);
    let reply = second.keyed_export("saved", input("export")).await;
    assert_eq!(reply["result"], second.saved("cover.png"));
    drop(release);
}

#[test]
fn the_clean_up_at_the_start_removes_only_what_is_old() {
    let person = ScratchDir::new("photoshop-clean-up");
    let (temporary, home) = (person.join("temporary"), person.join("home"));
    let alfonso = home.join("Pictures/Alfonso");
    std::fs::create_dir_all(&alfonso).unwrap();
    std::fs::create_dir(&temporary).unwrap();
    for (digit, old) in [("a", true), ("b", false)] {
        let random = digit.repeat(32);
        let folder = temporary.join(format!("alfonso-photoshop-export-{random}"));
        let staging = alfonso.join(format!(".photoshop-export-{random}.partial"));
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(&staging, "").unwrap();
        if old {
            set_old(&folder);
            set_old(&staging);
        }
    }
    let ended = command::clean_up(temporary.clone(), home).unwrap().join();
    ended.unwrap();
    for folder in [&temporary, &alfonso] {
        let left = entries(folder);
        assert_eq!(left.len(), 1);
        assert!(left[0].to_str().unwrap().contains(&"b".repeat(32)));
    }
}

/// `main` ends the module by dropping its runtime, as this does.
#[test]
fn the_end_of_the_module_waits_for_no_export_and_publishes_nothing() {
    for moment in [None, Some(Moment::Staged), Some(Moment::GateTaken)] {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let (desk, release) = runtime.block_on(async {
            let desk = desk(&[(1, "cover.psd")]);
            let (held, release) = match moment.clone() {
                // Photoshop hangs, and answers after the module has ended.
                None => desk.hold_exports(),
                Some(moment) => desk.hold_at(moment),
            };
            let _outgoing = desk.start(7, "export").await;
            reached(held).await;
            (desk, release)
        });
        let began = Clock::now();
        drop(runtime);
        assert!(began.elapsed() < Duration::from_secs(1), "{moment:?}");

        drop(release);
        let end = Clock::now() + HANG_GUARD;
        while desk.turn.available_permits() == 0 {
            assert!(Clock::now() < end);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(desk.pictures(), [""; 0], "{moment:?}");
        assert_eq!(desk.alfonso().exists(), moment.is_some());
    }
}

/// A stop from the daemon, as when it shuts the module down, is a stop like
/// any other: before the gate it ends the export.
#[tokio::test]
async fn a_draining_module_stops_an_export_that_has_not_committed() {
    let desk = desk(&[(1, "cover.psd")]);
    let (at_staged, release) = desk.hold_at(Moment::Staged);
    let _outgoing = desk.start(7, "export").await;
    reached(at_staged).await;
    desk.f
        .planes
        .cancellations
        .stop_all(TerminalCause::Draining);
    drop(release);
    assert_eq!(desk.outcomes(1).await, ["cancelled"]);
    assert_eq!(desk.pictures(), [""; 0]);
}

const MARKED: i32 = 2_147_483_641;
const CLOSED: i32 = 2_147_483_642;

#[tokio::test]
async fn the_journal_has_the_format_of_each_export_and_nothing_that_identifies_it() {
    let desk = desk(&[(MARKED, "private-document-marker.psd")]);
    let marks = desk.f.planes.private_content.state_for_test();
    let named = "private-name-marker";
    let export = |document: i32, format: &str| json!({"document": document, "format": format});
    let calls = [
        ("documents", json!({}), "ok", None),
        ("export", export(MARKED, "png"), "ok", Some("png")),
        (
            "export",
            json!({"document": MARKED, "format": "jpeg", "quality": 37, "name": named}),
            "ok",
            Some("jpeg"),
        ),
        (
            "export",
            export(CLOSED, "png"),
            "document_not_open",
            Some("png"),
        ),
        (
            "export",
            export(CLOSED, "jpeg"),
            "document_not_open",
            Some("jpeg"),
        ),
        (
            "export",
            json!({"document": MARKED, "format": "png", "name": format!("{named}/a")}),
            "ability_input_invalid",
            None,
        ),
        (
            "export",
            export(MARKED, "private-format-marker"),
            "ability_input_invalid",
            None,
        ),
        (
            "documents",
            export(MARKED, "png"),
            "ability_input_invalid",
            None,
        ),
    ];
    let mut expected = Vec::new();
    for (action, input, outcome, format) in calls {
        desk.call(action, input).await;
        expected.push((action, outcome, format));
    }
    #[cfg(app_commands_reviewed)]
    {
        seed(&desk.f);
        wire_call(&desk.f, command("create_draft", MAIL, "", None)).await;
        expected.push(("create_draft", "created", None));
    }

    // The export goes on after its call was answered.
    let (at_gate, release) = desk.hold_at(Moment::GateTaken);
    let request = keyed_request("export", &export(MARKED, "jpeg"), Some("ended"));
    let (writer, mut outgoing) = mpsc::channel(8);
    crate::handle_frame_for_test(raw(CHANNEL, 7, request), &writer, &desk.f.planes)
        .await
        .unwrap();
    reached(at_gate).await;
    desk.end("stop").await;
    answered_as_unknown(&desk, "stop", &mut outgoing).await;
    drop(release);
    expected.push(("export", "ok", Some("jpeg")));
    desk.outcomes(expected.len()).await;

    let rows = audit(&desk.f).await;
    for (row, (command, outcome, format)) in rows.iter().zip(&expected) {
        assert_eq!(row["command"], *command, "{row}");
        assert_eq!(row["outcome"], *outcome, "{row}");
        assert_eq!(
            row.get("format"),
            format.map(|format| json!(format)).as_ref()
        );
        assert!(row["duration_ms"].is_u64(), "{row}");
        let mut members: Vec<_> = row.as_object().unwrap().keys().collect();
        members.retain(|member| *member != "format");
        members.sort();
        assert_eq!(
            members,
            [
                "ability",
                "command",
                "duration_ms",
                "event",
                "host_calls",
                "operation",
                "outcome",
                "package_digest",
                "version",
            ]
        );
    }

    let journal = desk.f.planes.browser.journal_export_for_test().await;
    for private in [
        "private-document-marker",
        named,
        "private-format-marker",
        &MARKED.to_string(),
        &CLOSED.to_string(),
        desk.person.path().to_str().unwrap(),
        "Pictures",
    ] {
        assert!(!journal.contains(private), "{private} is in the journal");
    }
    assert_eq!(desk.f.planes.private_content.state_for_test(), marks);
}
