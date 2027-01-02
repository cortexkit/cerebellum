//! A Photoshop that exists only in this process. It keeps the promises of the
//! real adapter: it asks before each request and gives up at the request's time
//! limit. No Apple Event is sent, and no program is looked for or started.
//!
//! It answers as the real Photoshop 2026 did, which is written down under
//! "Measured" in `crates/cerebellum-macos/src/photoshop/dictionary.md`. Two things
//! weren't measured and are assumed: while Photoshop may show no windows, bringing
//! a document to the front that isn't open is refused like running an Action that
//! doesn't exist, and so is exporting such a document.
#![cfg_attr(
    not(test),
    allow(dead_code, reason = "the library's own tests use more of it")
)]

use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc as blocking, Arc, Mutex,
    },
    time::{Duration, Instant as Clock},
};

use cerebellum_ability::app_command::{CommandArgs, PhotoshopFormat};
use serde_json::{json, Value};
use tokio::sync::{Notify, Semaphore};

use super::HANG_GUARD;
use crate::ability_use::host_command::{Outcome, TestAdapter};
use cerebellum_ability_service::for_tests::photoshop::{
    self as command, Automation, Dialogs, Ended, Moment, Photoshop, RequestError, RequestTime, Why,
};

/// Time that no test uses up.
pub(crate) const PLENTY: Duration = HANG_GUARD;

/// Three by two pixels, with nothing but the header. The host never decodes a
/// picture.
#[rustfmt::skip]
const JPEG: [u8; 17] = [
    0xff, 0xd8, // start
    0xff, 0xc0, 0, 11, 8, 0, 2, 0, 3, 1, 1, 0x11, 0, // height, width, one colour part
    0xff, 0xd9, // end
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Sent {
    Numbers,
    Current,
    Name(i32),
    Mode(i32),
    BitsPerChannel(i32),
    Export(i32, PhotoshopFormat),
    Dialogs,
    SetDialogs(Dialogs),
    SetCurrent(i32),
}
use Sent::{Current, Export, Name, Numbers, SetCurrent, SetDialogs};

/// What the pretend app does with a request it got.
pub(crate) enum Act {
    Answer,
    Fail(Why, Ended),
    /// Never answer, so that the adapter gives up at the time limit. The request
    /// is lost.
    Hang,
    /// A window of Photoshop opens first. Until it is closed, nothing is
    /// answered. Then every request that has come meanwhile is carried out, also
    /// one whose sender has given up.
    Window,
}

type Hook = Arc<dyn Fn(Sent) -> Act + Send + Sync>;
type Prompt = Box<dyn FnOnce() -> Automation + Send>;
/// A request that waits until the window is closed.
type Waiting = Box<dyn FnOnce(&App) + Send>;
type DocumentCodes = ([u8; 4], [u8; 4]);
pub(crate) type Spoil = fn(&Path);

pub(crate) struct App {
    pub(crate) open: Mutex<Vec<(i32, String)>>,
    kinds: Mutex<HashMap<i32, DocumentCodes>>,
    pub(crate) front: Mutex<Option<i32>>,
    pub(crate) picture: Vec<u8>,
    /// Why no copy can be selected.
    pub(crate) not_found: Mutex<Option<Why>>,
    /// This copy quit or was replaced.
    pub(crate) gone: AtomicBool,
    /// What macOS says, one per read. The last one stays.
    pub(crate) automation: Mutex<VecDeque<Automation>>,
    pub(crate) state_reads: AtomicUsize,
    pub(crate) questions: AtomicUsize,
    prompt: Mutex<Option<Prompt>>,
    /// Takes the place of the usual five-second read limit.
    pub(crate) read_limit: Mutex<Duration>,
    pub(crate) sent: Mutex<Vec<(Sent, RequestTime)>>,
    pub(crate) folders: Mutex<Vec<PathBuf>>,
    /// Changes the private folder once the picture is in it.
    pub(crate) spoil: Mutex<Option<Spoil>>,
    pub(crate) act: Mutex<Option<Hook>>,
    pub(crate) dialogs: Mutex<Dialogs>,
    /// Photoshop is the application in front.
    pub(crate) in_front: AtomicBool,
    /// The requests that wait, while a window is open.
    window: Mutex<Option<Vec<Waiting>>>,
}

impl App {
    pub(crate) fn sent(&self) -> Vec<Sent> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .map(|sent| sent.0)
            .collect()
    }

    pub(crate) fn on_request(&self, act: impl Fn(Sent) -> Act + Send + Sync + 'static) {
        *self.act.lock().unwrap() = Some(Arc::new(act));
    }

    pub(crate) fn says(&self, states: impl IntoIterator<Item = Automation>) {
        *self.automation.lock().unwrap() = states.into_iter().collect();
    }

    pub(crate) fn state_reads(&self) -> usize {
        self.state_reads.load(Ordering::SeqCst)
    }

    pub(crate) fn on_question(&self, prompt: impl FnOnce() -> Automation + Send + 'static) {
        *self.prompt.lock().unwrap() = Some(Box::new(prompt));
    }

    pub(crate) fn close(&self, document: i32) {
        let mut open = self.open.lock().unwrap();
        open.retain(|(id, _)| *id != document);
        self.kinds.lock().unwrap().remove(&document);
        let mut front = self.front.lock().unwrap();
        if *front == Some(document) {
            *front = open.first().map(|(id, _)| *id);
        }
    }

    pub(crate) fn front(&self) -> Option<i32> {
        *self.front.lock().unwrap()
    }

    /// The person clicks another document.
    pub(crate) fn click_on(&self, document: i32) {
        *self.front.lock().unwrap() = Some(document);
    }

    pub(crate) fn dialogs(&self) -> Dialogs {
        *self.dialogs.lock().unwrap()
    }

    pub(crate) fn window_is_open(&self) -> bool {
        self.window.lock().unwrap().is_some()
    }

    fn open_window(&self) {
        self.window.lock().unwrap().get_or_insert_default();
    }

    /// The person closes the window, and Photoshop does what it was asked
    /// meanwhile. True if there was a window.
    pub(crate) fn close_window(&self) -> bool {
        let Some(waiting) = self.window.lock().unwrap().take() else {
            return false;
        };
        for request in waiting {
            self.carry_out(request);
        }
        true
    }

    /// Do it now, or once the window that is open is closed.
    fn carry_out(&self, request: Waiting) {
        let mut window = self.window.lock().unwrap();
        match &mut *window {
            Some(waiting) => waiting.push(request),
            None => {
                drop(window);
                request(self);
            }
        }
    }

    fn name(&self, document: i32) -> Option<String> {
        let open = self.open.lock().unwrap();
        let found = open.iter().find(|(id, _)| *id == document);
        found.map(|(_, name)| name.clone())
    }

    pub(crate) fn set_kind(&self, document: i32, mode: &[u8; 4], bits: &[u8; 4]) {
        self.kinds.lock().unwrap().insert(document, (*mode, *bits));
    }

    fn kind(&self, document: i32) -> Result<DocumentCodes, Why> {
        if self.name(document).is_none() {
            return Err(NOT_AVAILABLE);
        }
        let kinds = self.kinds.lock().unwrap();
        Ok(kinds
            .get(&document)
            .copied()
            .unwrap_or((*b"e082", *b"Eigt")))
    }
}

/// The answer about a document that isn't open.
const NOT_AVAILABLE: Why = Why::NotAvailable(8800);

fn failed(why: Why, ended: Ended) -> RequestError {
    RequestError { why, ended }
}

#[derive(Clone)]
struct Copy(Arc<App>);

impl Copy {
    /// `answer` is what Photoshop does and says, once no window is open.
    fn exchange<T: Send + 'static>(
        &self,
        request: Sent,
        time: RequestTime,
        before: impl FnOnce() -> bool,
        answer: impl FnOnce(&App) -> Result<T, Why> + Send + 'static,
    ) -> Result<T, RequestError> {
        let changes = matches!(request, Export(..) | SetDialogs(_) | SetCurrent(_));
        let app = &self.0;
        if app.gone.load(Ordering::SeqCst) {
            return Err(failed(Why::Restarted, Ended::NotSent));
        }
        if !before() {
            return Err(failed(Why::Stopped, Ended::NotSent));
        }
        let now = Clock::now();
        let read_limit = *app.read_limit.lock().unwrap();
        let (end, late) = if !changes && now + read_limit < time.deadline {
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
            Act::Answer | Act::Window if Clock::now() < end => {
                if matches!(act, Act::Window) {
                    app.open_window();
                }
                let (reply, replied) = blocking::channel();
                app.carry_out(Box::new(move |app| {
                    let answer = answer(app);
                    // Unless it may never show one, Photoshop tells the person
                    // about an error, and the sender only afterwards.
                    if changes
                        && matches!(answer, Err(Why::NotAvailable(_)))
                        && app.dialogs() != Dialogs::Never
                    {
                        app.open_window();
                        app.carry_out(Box::new(move |_| {
                            let _ = reply.send(Err(Why::WindowClosed));
                        }));
                    } else {
                        let _ = reply.send(answer);
                    }
                }));
                let left = end.saturating_duration_since(Clock::now());
                if let Ok(answer) = replied.recv_timeout(left) {
                    return answer.map_err(|why| failed(why, Ended::Replied));
                }
            }
            Act::Answer | Act::Window => {}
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

    fn ask_automation(&self) -> Result<Automation, RequestError> {
        self.0.questions.fetch_add(1, Ordering::SeqCst);
        let prompt = self
            .0
            .prompt
            .lock()
            .unwrap()
            .take()
            .expect("unexpected question");
        let answer = prompt();
        self.0.says([answer]);
        if self.0.gone.load(Ordering::SeqCst) {
            return Err(failed(Why::Restarted, Ended::NotSent));
        }
        Ok(answer)
    }

    fn document_numbers(
        &self,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<Vec<i32>, RequestError> {
        self.exchange(Numbers, time, before, |app| {
            Ok(app.open.lock().unwrap().iter().map(|(id, _)| *id).collect())
        })
    }

    fn current_document(
        &self,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<Option<i32>, RequestError> {
        self.exchange(Current, time, before, |app| Ok(app.front()))
    }

    fn document_name(
        &self,
        document: i32,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<String, RequestError> {
        self.exchange(Name(document), time, before, move |app| {
            app.name(document).ok_or(NOT_AVAILABLE)
        })
    }

    fn document_mode(
        &self,
        document: i32,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<[u8; 4], RequestError> {
        self.exchange(Sent::Mode(document), time, before, move |app| {
            app.kind(document).map(|(mode, _)| mode)
        })
    }

    fn document_bits_per_channel(
        &self,
        document: i32,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<[u8; 4], RequestError> {
        self.exchange(Sent::BitsPerChannel(document), time, before, move |app| {
            app.kind(document).map(|(_, bits)| bits)
        })
    }

    fn export(
        &self,
        document: i32,
        format: PhotoshopFormat,
        folder: &Path,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<(), RequestError> {
        let into = folder.to_owned();
        self.exchange(
            Export(document, format),
            time,
            || {
                self.0.folders.lock().unwrap().push(folder.to_owned());
                before()
            },
            move |app| {
                if app.name(document).is_none() {
                    return Err(NOT_AVAILABLE);
                }
                if app.front() != Some(document) {
                    return Err(Why::NotInFront);
                }
                let (file, picture) = match format {
                    PhotoshopFormat::Png => ("export.png", &app.picture[..]),
                    PhotoshopFormat::Jpeg { .. } => ("export.jpg", &JPEG[..]),
                };
                if std::fs::write(into.join(file), picture).is_err() {
                    return Err(Why::NoFolder(-120));
                }
                if let Some(spoil) = *app.spoil.lock().unwrap() {
                    spoil(&into);
                }
                Ok(())
            },
        )
    }

    fn dialogs(
        &self,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<Dialogs, RequestError> {
        self.exchange(Sent::Dialogs, time, before, |app| Ok(app.dialogs()))
    }

    fn set_dialogs(
        &self,
        dialogs: Dialogs,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<(), RequestError> {
        self.exchange(SetDialogs(dialogs), time, before, move |app| {
            *app.dialogs.lock().unwrap() = dialogs;
            Ok(())
        })
    }

    fn set_current_document(
        &self,
        document: i32,
        time: RequestTime,
        before: impl FnOnce() -> bool,
    ) -> Result<(), RequestError> {
        self.exchange(SetCurrent(document), time, before, move |app| {
            app.name(document).ok_or(NOT_AVAILABLE)?;
            app.click_on(document);
            Ok(())
        })
    }

    fn is_in_front(&self) -> bool {
        self.0.in_front.load(Ordering::SeqCst)
    }
}

type Watch = Arc<dyn Fn(Moment) + Send + Sync>;

/// The pretend app, a person's folders and the turn, for one host.
pub(crate) struct Stage {
    pub(crate) app: Arc<App>,
    /// Holds the person's `home` and `temporary` folders.
    pub(crate) person: PathBuf,
    /// The time each new call gets.
    time: Arc<Mutex<Duration>>,
    /// How many calls have reached the commands.
    pub(crate) entered: Arc<AtomicUsize>,
    /// Looks at every export, and may hold it or let it crash.
    watch: Arc<Mutex<Option<Watch>>>,
    pub(crate) turn: Arc<Semaphore>,
    question: Arc<command::Question>,
    /// The next worker, or the one that is running, panics.
    pub(crate) lose_worker: Arc<Notify>,
    pub(crate) free_space: Arc<AtomicU64>,
}

impl Stage {
    /// `person` is an empty folder. The first of the `open` documents is the
    /// current one.
    pub(crate) fn new(person: &Path, open: &[(i32, &str)]) -> Self {
        std::fs::create_dir_all(person.join("home/Pictures")).unwrap();
        std::fs::create_dir(person.join("temporary")).unwrap();
        let app = Arc::new(App {
            open: Mutex::new(
                open.iter()
                    .map(|(id, name)| (*id, (*name).into()))
                    .collect(),
            ),
            kinds: Mutex::default(),
            front: Mutex::new(open.first().map(|(id, _)| *id)),
            picture: png(3, 2),
            not_found: Mutex::default(),
            gone: AtomicBool::new(false),
            automation: Mutex::default(),
            state_reads: AtomicUsize::new(0),
            questions: AtomicUsize::new(0),
            prompt: Mutex::default(),
            read_limit: Mutex::new(PLENTY / 2),
            sent: Mutex::default(),
            folders: Mutex::default(),
            spoil: Mutex::default(),
            act: Mutex::default(),
            dialogs: Mutex::new(Dialogs::Errors),
            in_front: AtomicBool::new(false),
            window: Mutex::default(),
        });
        Self {
            app,
            person: person.to_owned(),
            time: Arc::new(Mutex::new(PLENTY)),
            entered: Arc::default(),
            watch: Arc::default(),
            turn: Arc::new(Semaphore::new(1)),
            question: Arc::default(),
            lose_worker: Arc::default(),
            free_space: Arc::new(AtomicU64::new(1024 * 1024 * 1024)),
        }
    }

    /// Runs the two commands against the pretend app, and every other command
    /// with `mail`.
    pub(crate) fn adapter(&self, mail: TestAdapter) -> TestAdapter {
        let watch = self.watch.clone();
        let free_space = self.free_space.clone();
        let surroundings = command::surroundings(
            self.person.join("temporary"),
            self.person.join("home"),
            self.turn.clone(),
            PLENTY,
            move |moment| {
                let look = watch.lock().unwrap().clone();
                if let Some(look) = look {
                    look(moment);
                }
            },
            move || free_space.load(Ordering::SeqCst),
        );
        let (app, time, entered) = (self.app.clone(), self.time.clone(), self.entered.clone());
        let lose_worker = self.lose_worker.clone();
        let question = self.question.clone();
        Arc::new(move |context, args| {
            let question = question.clone();
            let copy = Copy(app.clone());
            let find = move |_| match *copy.0.not_found.lock().unwrap() {
                Some(why) => Err(failed(why, Ended::NotSent)),
                None => Ok(copy.clone()),
            };
            let time = *time.lock().unwrap();
            entered.fetch_add(1, Ordering::SeqCst);
            match args {
                CommandArgs::PhotoshopDocuments => Box::pin(async move {
                    Outcome::Photoshop(command::documents(context, time, question, find).await)
                }),
                CommandArgs::PhotoshopExport(export) => {
                    let surroundings = command::with_time(&surroundings, time);
                    let lost = lose_worker.clone();
                    Box::pin(async move {
                        tokio::select! {
                            answer = command::export(context, export, surroundings, question, find) => {
                                Outcome::Photoshop(answer)
                            }
                            () = lost.notified() => panic!("the worker is lost"),
                        }
                    })
                }
                args => mail(context, args),
            }
        })
    }

    pub(crate) fn give(&self, time: Duration) {
        *self.time.lock().unwrap() = time;
    }

    pub(crate) fn permission_waiters(&self) -> usize {
        self.question.waiters()
    }

    pub(crate) fn alfonso(&self) -> PathBuf {
        self.person.join("home/Pictures/Alfonso")
    }

    /// The names in Pictures › Alfonso, the staging files included.
    pub(crate) fn pictures(&self) -> Vec<String> {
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
    pub(crate) fn saved(&self, name: &str) -> Value {
        let file = self.alfonso().join(name);
        assert_eq!(std::fs::read(&file).unwrap(), self.app.picture);
        json!({"file": file, "width": 3, "height": 2, "bytes": self.app.picture.len()})
    }

    pub(crate) fn private_folders(&self) -> Vec<PathBuf> {
        entries(&self.person.join("temporary"))
    }

    /// Hold every export at its request until the returned sender is dropped.
    pub(crate) fn hold_exports(&self) -> (blocking::Receiver<()>, blocking::Sender<()>) {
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

    pub(crate) fn watch(&self, look: impl Fn(Moment) + Send + Sync + 'static) {
        *self.watch.lock().unwrap() = Some(Arc::new(look));
    }

    /// Hold the next export at this moment until the returned sender is
    /// dropped.
    pub(crate) fn hold_at(&self, moment: Moment) -> (blocking::Receiver<()>, blocking::Sender<()>) {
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

pub(crate) fn entries(folder: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect()
}
