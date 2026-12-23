//! A Photoshop that exists only in this process. It keeps the promises of the
//! real adapter: it asks before each request and gives up at the request's time
//! limit. No Apple Event is sent, and no program is looked for or started.
#![cfg_attr(
    not(test),
    allow(dead_code, reason = "the library's own tests use more of it")
)]

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc as blocking, Arc, Mutex,
    },
    time::{Duration, Instant as Clock},
};

use cerebellum_ability::app_command::{CommandArgs, PhotoshopFormat};
use serde_json::{json, Value};
use tokio::sync::{Notify, Semaphore};

use super::HANG_GUARD;
use crate::{
    ability_use::host_command::{Outcome, TestAdapter},
    photoshop_export::command::{
        self, Automation, Ended, Moment, Photoshop, RequestError, RequestTime, Surroundings, Why,
    },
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
    Export(i32, PhotoshopFormat),
}
use Sent::{Current, Export, Name, Numbers};

/// What the pretend app does with a request it got.
pub(crate) enum Act {
    Answer,
    Fail(Why, Ended),
    /// Never answer, so that the adapter gives up at the time limit.
    Hang,
}

type Hook = Arc<dyn Fn(Sent) -> Act + Send + Sync>;
pub(crate) type Spoil = fn(&Path);

pub(crate) struct App {
    pub(crate) open: Mutex<Vec<(i32, String)>>,
    pub(crate) front: Mutex<Option<i32>>,
    pub(crate) picture: Vec<u8>,
    /// Why no copy can be selected.
    pub(crate) not_found: Mutex<Option<Why>>,
    /// This copy quit or was replaced.
    pub(crate) gone: AtomicBool,
    /// What macOS says, one per read. The last one stays.
    pub(crate) automation: Mutex<VecDeque<Automation>>,
    pub(crate) state_reads: AtomicUsize,
    /// Takes the place of "5 seconds" and "the last second".
    pub(crate) read_limit: Mutex<Duration>,
    pub(crate) last_look: Duration,
    pub(crate) sent: Mutex<Vec<(Sent, RequestTime)>>,
    pub(crate) folders: Mutex<Vec<PathBuf>>,
    /// Changes the private folder once the picture is in it.
    pub(crate) spoil: Mutex<Option<Spoil>>,
    pub(crate) act: Mutex<Option<Hook>>,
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

    pub(crate) fn close(&self, document: i32) {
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
                    PhotoshopFormat::Jpeg { .. } => {
                        std::fs::write(folder.join("export.jpg"), JPEG).unwrap();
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
    /// The next worker, or the one that is running, panics.
    pub(crate) lose_worker: Arc<Notify>,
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
        Self {
            app,
            person: person.to_owned(),
            time: Arc::new(Mutex::new(PLENTY)),
            entered: Arc::default(),
            watch: Arc::default(),
            turn: Arc::new(Semaphore::new(1)),
            lose_worker: Arc::default(),
        }
    }

    /// Runs the two commands against the pretend app, and every other command
    /// with `mail`.
    pub(crate) fn adapter(&self, mail: TestAdapter) -> TestAdapter {
        let watch = self.watch.clone();
        let surroundings = Surroundings {
            temporary: self.person.join("temporary"),
            home: self.person.join("home"),
            turn: self.turn.clone(),
            time: PLENTY,
            watch: Some(Arc::new(move |moment| {
                let look = watch.lock().unwrap().clone();
                if let Some(look) = look {
                    look(moment);
                }
            })),
        };
        let (app, time, entered) = (self.app.clone(), self.time.clone(), self.entered.clone());
        let lose_worker = self.lose_worker.clone();
        Arc::new(move |context, args| {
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
                args => mail(context, args),
            }
        })
    }

    pub(crate) fn give(&self, time: Duration) {
        *self.time.lock().unwrap() = time;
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
