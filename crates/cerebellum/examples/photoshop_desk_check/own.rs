//! The documents of the check in Photoshop: which ones are its own, and how they
//! are made, opened, shown and removed. Everything goes through fixed scripts,
//! which check on their own that a document belongs to the check.

use std::{path::PathBuf, time::Duration};

use crate::actions::read_numbers;

/// The fixed scripts that are about the check's documents or the Actions. Each
/// does what the file of the same name says. The one that keeps Photoshop busy
/// isn't among them, because it runs on a thread of its own.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Script {
    Make,
    Open,
    State,
    Front,
    Close,
    CountActions,
    FindActions,
}

pub struct Input<'a> {
    pub folder: &'a std::path::Path,
    pub made: &'a [i32],
    pub about: &'a str,
}

/// Photoshop, or a pretend one.
pub trait Photoshop {
    /// The answer of the script, or what happened instead.
    fn run(&mut self, script: Script, input: &Input, time: Duration) -> Result<String, String>;
    fn wait(&mut self, time: Duration);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OwnDocument {
    pub id: i32,
    pub front: bool,
    pub unchanged: bool,
    pub history: i64,
}

#[derive(Debug, Eq, PartialEq)]
pub struct State {
    /// How many documents are open, those of the person included.
    pub open: i64,
    pub own: Vec<OwnDocument>,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub struct Closed {
    pub closed: i64,
    /// Documents of the check that are still open. `None` if Photoshop never
    /// said.
    pub left: Option<i64>,
    pub front_restored: bool,
}

const SCRIPT_TIME: Duration = Duration::from_secs(30);
/// How often closing is tried, and how long each try and each pause may take. A
/// dialog that the check left open keeps Photoshop from closing anything.
const CLOSE_TRIES: u32 = 6;
const CLOSE_TIME: Duration = Duration::from_secs(8);
const CLOSE_PAUSE: Duration = Duration::from_secs(2);

pub struct OwnDocuments {
    folder: PathBuf,
    made: Vec<i32>,
    /// The document that was in front before the check, or 0 if none was open.
    front_before: i32,
    /// Something was sent that can have opened a document.
    used: bool,
}

impl OwnDocuments {
    pub fn new(folder: PathBuf) -> Self {
        Self {
            folder,
            made: Vec::new(),
            front_before: 0,
            used: false,
        }
    }

    pub fn remember_front(&mut self, document: Option<i32>) {
        self.front_before = document.unwrap_or(0);
    }

    pub fn run(
        &self,
        app: &mut impl Photoshop,
        script: Script,
        about: &str,
        time: Duration,
    ) -> Result<String, String> {
        let input = Input {
            folder: &self.folder,
            made: &self.made,
            about,
        };
        let answer = app.run(script, &input, time)?;
        if answer.starts_with("failed ") {
            return Err(format!("the script {script:?} {answer}"));
        }
        Ok(answer)
    }

    /// The id, and how many artboards or slices the document has.
    pub fn make(&mut self, app: &mut impl Photoshop, name: &str) -> Result<(i32, i64), String> {
        self.used = true;
        let answer = self.run(app, Script::Make, name, SCRIPT_TIME)?;
        let [id, parts] = read_numbers(&answer).ok_or("unreadable answer")?;
        let id = as_id(id)?;
        self.made.push(id);
        Ok((id, parts))
    }

    /// Open a file below the check's folder, and return the document's id.
    pub fn open(&mut self, app: &mut impl Photoshop, file: &str) -> Result<i32, String> {
        self.used = true;
        let answer = self.run(app, Script::Open, file, SCRIPT_TIME)?;
        let [id] = read_numbers(&answer).ok_or("unreadable answer")?;
        as_id(id)
    }

    pub fn state(&self, app: &mut impl Photoshop) -> Result<State, String> {
        let answer = self.run(app, Script::State, "", SCRIPT_TIME)?;
        read_state(&answer).ok_or_else(|| "unreadable answer".to_owned())
    }

    /// Put a document of the check in front of the others inside Photoshop.
    pub fn to_front(&self, app: &mut impl Photoshop, document: i32) -> Result<(), String> {
        let answer = self.run(app, Script::Front, &document.to_string(), SCRIPT_TIME)?;
        if answer == document.to_string() {
            Ok(())
        } else {
            Err("another document is in front inside Photoshop".to_owned())
        }
    }

    /// Close every document of the check without saving, and put the person's in
    /// front again. Nothing is asked if the check never opened a document.
    pub fn close_all(&mut self, app: &mut impl Photoshop) -> Option<Closed> {
        if !self.used {
            return None;
        }
        let front = self.front_before.to_string();
        let mut all = Closed::default();
        for again in 0..CLOSE_TRIES {
            if again > 0 {
                app.wait(CLOSE_PAUSE);
            }
            let answer = self.run(app, Script::Close, &front, CLOSE_TIME);
            let answer = answer.ok().and_then(|answer| read_numbers(&answer));
            if let Some([closed, left, restored]) = answer {
                all.closed += closed;
                all.left = Some(left);
                all.front_restored = restored == 1;
                if left == 0 {
                    break;
                }
            }
        }
        Some(all)
    }
}

fn as_id(number: i64) -> Result<i32, String> {
    match i32::try_from(number) {
        Ok(id) if id > 0 => Ok(id),
        _ => Err("an answer without a document's id".to_owned()),
    }
}

fn read_state(answer: &str) -> Option<State> {
    let mut lines = answer.lines();
    let [open] = read_numbers(lines.next()?)?;
    let own = lines.map(|line| {
        let [id, front, unchanged, history] = read_numbers(line)?;
        Some(OwnDocument {
            id: as_id(id).ok()?,
            front: front == 1,
            unchanged: unchanged == 1,
            history,
        })
    });
    Some(State {
        open,
        own: own.collect::<Option<_>>()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FOLDER: &str = "/tmp/cereb-desk/run/documents";

    /// Documents by id, each with its file if it has one.
    struct Pretend {
        open: Vec<(i32, Option<String>)>,
        front: i32,
        next: i32,
        /// How many requests from now on get no answer.
        silent: u32,
        asked: Vec<Script>,
    }

    impl Pretend {
        /// The person has a saved and an unsaved document.
        fn new() -> Self {
            Self {
                open: vec![(3, Some("/Users/me/desk-same.psd".to_owned())), (4, None)],
                front: 4,
                next: 5,
                silent: 0,
                asked: Vec::new(),
            }
        }

        fn add(&mut self, file: Option<String>) -> i32 {
            self.open.push((self.next, file));
            self.front = self.next;
            self.next += 1;
            self.front
        }
    }

    impl Photoshop for Pretend {
        fn run(&mut self, script: Script, input: &Input, _: Duration) -> Result<String, String> {
            self.asked.push(script);
            if self.silent > 0 {
                self.silent -= 1;
                return Err("no reply in time".to_owned());
            }
            let folder = format!("{}/", input.folder.display());
            let is_own = |(id, file): &(i32, Option<String>)| {
                let in_folder = file.as_ref().is_some_and(|file| file.starts_with(&folder));
                in_folder || input.made.contains(id)
            };
            Ok(match script {
                Script::Make => format!("{} 2", self.add(None)),
                Script::Open => self.add(Some(folder.clone() + input.about)).to_string(),
                Script::Front => {
                    let wanted = input.about.parse().unwrap();
                    if self.open.iter().any(|one| one.0 == wanted && is_own(one)) {
                        self.front = wanted;
                    }
                    self.front.to_string()
                }
                Script::Close => {
                    let before = self.open.len();
                    self.open.retain(|one| !is_own(one));
                    let wanted = input.about.parse().unwrap();
                    let there = self.open.iter().any(|(id, _)| *id == wanted);
                    if there {
                        self.front = wanted;
                    }
                    let restored = i32::from(there || wanted == 0);
                    format!("{} 0 {restored}", before - self.open.len())
                }
                _ => "failed 8800 3".to_owned(),
            })
        }

        fn wait(&mut self, _: Duration) {}
    }

    #[test]
    fn only_the_documents_of_the_check_are_closed_and_the_persons_is_in_front_again() {
        let mut app = Pretend::new();
        let mut own = OwnDocuments::new(FOLDER.into());
        own.remember_front(Some(app.front));
        let (made, _) = own.make(&mut app, "desk-unsaved").unwrap();
        let opened = own.open(&mut app, "one/desk-same.psd").unwrap();
        // A document of the person never comes to the front.
        assert!(own.to_front(&mut app, 3).is_err());
        own.to_front(&mut app, made).unwrap();
        assert_eq!((made, opened, app.front), (5, 6, 5));

        let closed = own.close_all(&mut app).unwrap();
        let expected = Closed {
            closed: 2,
            left: Some(0),
            front_restored: true,
        };
        assert_eq!(closed, expected);
        assert_eq!(app.open, Pretend::new().open);
        assert_eq!(app.front, 4);
    }

    #[test]
    fn a_document_whose_opening_got_no_answer_is_closed_too() {
        let mut app = Pretend::new();
        let mut own = OwnDocuments::new(FOLDER.into());
        own.remember_front(Some(app.front));
        app.silent = 1;
        assert!(own.open(&mut app, "one/desk-wide.psd").is_err());
        // Photoshop opens it afterwards.
        app.add(Some(format!("{FOLDER}/one/desk-wide.psd")));
        assert_eq!(own.close_all(&mut app).unwrap().closed, 1);
        assert_eq!(app.open, Pretend::new().open);
    }

    #[test]
    fn closing_is_tried_again_while_photoshop_is_silent_but_not_for_ever() {
        for (silent, left) in [(3, Some(0)), (1_000, None)] {
            let mut app = Pretend::new();
            let mut own = OwnDocuments::new(FOLDER.into());
            own.make(&mut app, "desk-unsaved").unwrap();
            app.silent = silent;
            assert_eq!(own.close_all(&mut app).unwrap().left, left);
            assert!(app.asked.len() <= 1 + CLOSE_TRIES as usize);
        }
    }

    #[test]
    fn a_run_that_opened_nothing_asks_nothing_at_the_end() {
        let mut app = Pretend::new();
        let mut own = OwnDocuments::new(FOLDER.into());
        assert_eq!(own.close_all(&mut app), None);
        assert!(app.asked.is_empty());
    }

    #[test]
    fn the_state_is_read_and_a_failed_script_is_an_error() {
        let state = read_state("4\n12 1 0 3\n15 0 1 -1").unwrap();
        assert_eq!((state.open, state.own.len()), (4, 2));
        let first = OwnDocument {
            id: 12,
            front: true,
            unchanged: false,
            history: 3,
        };
        assert_eq!(state.own[0], first);
        assert_eq!(read_state("4\n0 1 0 3"), None);
        let own = OwnDocuments::new(FOLDER.into());
        assert!(own.state(&mut Pretend::new()).is_err());
    }
}
