use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use super::wire::*;
use super::{remaining, NotesError, NotesProcess, FOLDER_TIME, MAKE_TIME, ONE_NOTE};
use crate::apple_events::native::{self, Code, Desc, ReplyError, SendError, Ticks, DIRECT};

// Notes bodies, plaintext and names intentionally have no Debug representation.
pub struct Account {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Eq, PartialEq)]
pub enum Container {
    Account(String),
    Folder(String),
}

pub struct Folder {
    pub id: String,
    pub name: String,
    pub account: Option<String>,
    pub container: Option<Container>,
    pub shared: Option<bool>,
}

pub struct NoteFlag {
    pub id: String,
    pub password_protected: bool,
    pub shared: Option<bool>,
    pub container: Option<Container>,
}

pub struct NoteFacts {
    pub id: String,
    pub name: String,
    pub created_unix_seconds: i64,
    pub modified_unix_seconds: i64,
    pub shared: Option<bool>,
}

impl NotesProcess {
    #[cfg(feature = "desk-probe")]
    pub fn make_fixture_folder(
        &self,
        parent: &Container,
        name: &str,
        deadline: Instant,
    ) -> Result<String, NotesError> {
        self.make_in(FOLDER, Some(parent), NAME, name, deadline)
    }

    #[cfg(feature = "desk-probe")]
    pub fn make_rich_fixture(
        &self,
        folder: &str,
        html: &str,
        deadline: Instant,
    ) -> Result<String, NotesError> {
        self.make_in(
            NOTE,
            Some(&Container::Folder(folder.to_owned())),
            BODY,
            html,
            deadline,
        )
    }

    #[cfg(feature = "desk-probe")]
    pub fn delete_fixture_folder(&self, id: &str, deadline: Instant) -> Result<(), NotesError> {
        self.delete_in(FOLDER, id, deadline)
    }

    #[cfg(feature = "desk-probe")]
    pub fn body_for_probe(&self, id: &str, deadline: Instant) -> Result<String, NotesError> {
        self.note_text(id, BODY, deadline.min(Instant::now() + ONE_NOTE))
    }

    #[cfg(feature = "desk-probe")]
    pub fn quit_for_probe(&self, deadline: Instant) -> Result<(), NotesError> {
        let event = Desc::event(
            self.process.pid(),
            native::code(b"aevt"),
            native::code(b"quit"),
        );
        self.exchange(event, deadline.min(Instant::now() + ONE_NOTE))?;
        Ok(())
    }

    pub fn accounts(&self, deadline: Instant) -> Result<Vec<Account>, NotesError> {
        let deadline = deadline.min(Instant::now() + FOLDER_TIME);
        let account = || all(root()?, ACCOUNT);
        let ids = self.text_column(account, ID, deadline)?;
        let names = self.text_column(account, NAME, deadline)?;
        if ids.len() != names.len() || ids != self.text_column(account, ID, deadline)? {
            return Err(NotesError::BadReply);
        }
        Ok(ids
            .into_iter()
            .zip(names)
            .map(|(id, name)| Account { id, name })
            .collect())
    }

    /// Root folders, an account's folders, or a folder's immediate children.
    pub fn folders(
        &self,
        in_container: Option<&Container>,
        deadline: Instant,
    ) -> Result<Vec<Folder>, NotesError> {
        let deadline = deadline.min(Instant::now() + FOLDER_TIME);
        let folders = || all(container_desc(in_container)?, FOLDER);
        let ids = self.text_column(folders, ID, deadline)?;
        let names = self.text_column(folders, NAME, deadline)?;
        let containers = self.column(folders, CONTAINER, deadline, container_value)?;
        let shared = self.column(folders, SHARED, deadline, |d| Ok(d.as_bool()))?;
        if [names.len(), containers.len(), shared.len()]
            .iter()
            .any(|count| *count != ids.len())
            || ids != self.text_column(folders, ID, deadline)?
        {
            return Err(NotesError::BadReply);
        }
        let mut accounts = HashMap::<String, Option<String>>::new();
        ids.into_iter()
            .zip(names)
            .zip(containers)
            .zip(shared)
            .map(|(((id, name), container), shared)| {
                let account = match (in_container, &container) {
                    (Some(Container::Account(account)), _)
                    | (_, Some(Container::Account(account))) => Some(account.clone()),
                    (_, Some(Container::Folder(parent))) => {
                        if let Some(account) = accounts.get(parent) {
                            account.clone()
                        } else {
                            let account = self.folder_account(parent, deadline)?;
                            accounts.insert(parent.clone(), account.clone());
                            account
                        }
                    }
                    _ => None,
                };
                Ok(Folder {
                    id,
                    name,
                    account,
                    container,
                    shared,
                })
            })
            .collect()
    }

    fn folder_account(
        &self,
        parent: &str,
        deadline: Instant,
    ) -> Result<Option<String>, NotesError> {
        let mut seen = HashSet::new();
        let mut current = parent.to_owned();
        loop {
            remaining(deadline)?;
            if !seen.insert(current.clone()) {
                return Err(NotesError::BadReply);
            }
            let reply = self.read_property(|| named(FOLDER, &current), CONTAINER, deadline)?;
            match container_value(reply)? {
                Some(Container::Folder(parent)) => current = parent,
                Some(Container::Account(account)) => return Ok(Some(account)),
                None => return Ok(None),
            }
        }
    }

    pub fn note_flags(
        &self,
        folder: Option<&str>,
        deadline: Instant,
    ) -> Result<Vec<NoteFlag>, NotesError> {
        self.read_note_flags(folder, false, deadline)
    }

    pub fn scoped_note_flags(
        &self,
        folder: &str,
        deadline: Instant,
    ) -> Result<Vec<NoteFlag>, NotesError> {
        self.read_note_flags(Some(folder), true, deadline)
    }

    fn read_note_flags(
        &self,
        folder: Option<&str>,
        check_container: bool,
        deadline: Instant,
    ) -> Result<Vec<NoteFlag>, NotesError> {
        let deadline = deadline.min(Instant::now() + FOLDER_TIME);
        let notes = || {
            all(
                match folder {
                    Some(id) => named(FOLDER, id)?,
                    None => root()?,
                },
                NOTE,
            )
        };
        let containers = check_container
            .then(|| self.column(notes, CONTAINER, deadline, container_value))
            .transpose()?;
        let locked = self.column(notes, LOCKED, deadline, |d| {
            d.as_bool().ok_or(NotesError::BadReply)
        })?;
        let ids = self.text_column(notes, ID, deadline)?;
        let shared = if check_container {
            vec![None; ids.len()]
        } else {
            self.column(notes, SHARED, deadline, |d| Ok(d.as_bool()))?
        };
        if ids.len() != locked.len()
            || ids.len() != shared.len()
            || containers
                .as_ref()
                .is_some_and(|containers| ids.len() != containers.len())
            || ids != self.text_column(notes, ID, deadline)?
        {
            return Err(NotesError::BadReply);
        }
        let containers = containers.unwrap_or_else(|| vec![None; ids.len()]);
        Ok(ids
            .into_iter()
            .zip(locked)
            .zip(shared)
            .zip(containers)
            .map(|(((id, password_protected), shared), container)| NoteFlag {
                id,
                password_protected,
                shared,
                container,
            })
            .collect())
    }

    /// Filter in Notes, so neither the name nor dates of a locked note are read.
    pub fn unlocked_facts(
        &self,
        folder: &str,
        deadline: Instant,
    ) -> Result<Vec<NoteFacts>, NotesError> {
        let deadline = deadline.min(Instant::now() + FOLDER_TIME);
        let notes = || unlocked(folder);
        let ids = self.text_column(notes, ID, deadline)?;
        let names = self.text_column(notes, NAME, deadline)?;
        let created = self.column(notes, CREATED, deadline, unix_time)?;
        let modified = self.column(notes, MODIFIED, deadline, unix_time)?;
        let shared = self.column(notes, SHARED, deadline, |answer| Ok(answer.as_bool()))?;
        if [names.len(), created.len(), modified.len(), shared.len()]
            .iter()
            .any(|count| *count != ids.len())
            || ids != self.text_column(notes, ID, deadline)?
        {
            return Err(NotesError::BadReply);
        }
        Ok(ids
            .into_iter()
            .zip(names)
            .zip(created)
            .zip(modified)
            .zip(shared)
            .map(
                |((((id, name), created_unix_seconds), modified_unix_seconds), shared)| NoteFacts {
                    id,
                    name,
                    created_unix_seconds,
                    modified_unix_seconds,
                    shared,
                },
            )
            .collect())
    }

    pub fn unlocked_plaintexts(
        &self,
        folder: &str,
        deadline: Instant,
    ) -> Result<Vec<(String, String)>, NotesError> {
        let deadline = deadline.min(Instant::now() + FOLDER_TIME);
        let notes = || unlocked(folder);
        let ids = self.text_column(notes, ID, deadline)?;
        let texts = self.text_column(notes, TEXT, deadline)?;
        if ids.len() != texts.len() || ids != self.text_column(notes, ID, deadline)? {
            return Err(NotesError::BadReply);
        }
        Ok(ids.into_iter().zip(texts).collect())
    }

    pub fn password_protected(&self, id: &str, deadline: Instant) -> Result<bool, NotesError> {
        self.note_property(id, LOCKED, deadline.min(Instant::now() + ONE_NOTE))?
            .as_bool()
            .ok_or(NotesError::BadReply)
    }

    pub fn note_facts(&self, id: &str, deadline: Instant) -> Result<NoteFacts, NotesError> {
        let deadline = deadline.min(Instant::now() + ONE_NOTE);
        if self.password_protected(id, deadline)? {
            return Err(NotesError::Locked);
        }
        let name = desc_text(self.note_property(id, NAME, deadline)?)?;
        let created_unix_seconds = unix_time(self.note_property(id, CREATED, deadline)?)?;
        let modified_unix_seconds = unix_time(self.note_property(id, MODIFIED, deadline)?)?;
        let shared = self.note_property(id, SHARED, deadline)?.as_bool();
        Ok(NoteFacts {
            id: id.to_owned(),
            name,
            created_unix_seconds,
            modified_unix_seconds,
            shared,
        })
    }

    pub fn plaintext(&self, id: &str, deadline: Instant) -> Result<String, NotesError> {
        let deadline = deadline.min(Instant::now() + ONE_NOTE);
        self.note_text(id, TEXT, deadline)
    }

    pub fn readback_plaintext(&self, id: &str, deadline: Instant) -> Result<String, NotesError> {
        self.note_text(
            id,
            TEXT,
            deadline.min(Instant::now() + Duration::from_secs(3)),
        )
    }

    fn note_text(&self, id: &str, key: Code, deadline: Instant) -> Result<String, NotesError> {
        if self.password_protected(id, deadline)? {
            return Err(NotesError::Locked);
        }
        desc_text(self.note_property(id, key, deadline)?)
    }

    pub fn note_container(
        &self,
        id: &str,
        deadline: Instant,
    ) -> Result<Option<Container>, NotesError> {
        container_value(self.note_property(
            id,
            CONTAINER,
            deadline.min(Instant::now() + ONE_NOTE),
        )?)
    }

    pub fn selection(&self, deadline: Instant) -> Result<Vec<String>, NotesError> {
        let answer =
            self.read_property(root, SELECTION, deadline.min(Instant::now() + ONE_NOTE))?;
        items(&answer, |d| object_id(&d, NOTE))
    }

    pub fn set_selection(&self, ids: &[String], deadline: Instant) -> Result<(), NotesError> {
        self.exchange(
            set_selection(self.process.pid(), ids),
            deadline.min(Instant::now() + ONE_NOTE),
        )?;
        Ok(())
    }

    pub fn make_note(
        &self,
        folder: &str,
        text: &str,
        deadline: Instant,
    ) -> Result<String, NotesError> {
        self.make_note_on_issue(folder, text, deadline, || {})
    }

    /// Call `issued` at the send boundary, after preflight can no longer refuse.
    pub fn make_note_on_issue(
        &self,
        folder: &str,
        text: &str,
        deadline: Instant,
        issued: impl FnOnce(),
    ) -> Result<String, NotesError> {
        self.make_in_on_issue(
            NOTE,
            Some(&Container::Folder(folder.to_owned())),
            BODY,
            &html(text),
            deadline,
            issued,
        )
    }

    pub fn delete_note(&self, id: &str, deadline: Instant) -> Result<(), NotesError> {
        self.delete_note_on_issue(id, deadline, || {})
    }

    /// Call `issued` at the send boundary, after preflight can no longer refuse.
    pub fn delete_note_on_issue(
        &self,
        id: &str,
        deadline: Instant,
        issued: impl FnOnce(),
    ) -> Result<(), NotesError> {
        self.delete_in_on_issue(NOTE, id, deadline, issued)
    }

    #[cfg(feature = "desk-probe")]
    fn make_in(
        &self,
        class: Code,
        into: Option<&Container>,
        key: Code,
        value: &str,
        deadline: Instant,
    ) -> Result<String, NotesError> {
        self.make_in_on_issue(class, into, key, value, deadline, || {})
    }

    fn make_in_on_issue(
        &self,
        class: Code,
        into: Option<&Container>,
        key: Code,
        value: &str,
        deadline: Instant,
        issued: impl FnOnce(),
    ) -> Result<String, NotesError> {
        let event = || {
            make(
                self.process.pid(),
                class,
                all(container_desc(into)?, class)?,
                key,
                value,
            )
        };
        let reply =
            self.exchange_on_issue(event(), deadline.min(Instant::now() + MAKE_TIME), issued)?;
        object_id(&direct(&reply)?, class)
    }

    #[cfg(feature = "desk-probe")]
    fn delete_in(&self, class: Code, id: &str, deadline: Instant) -> Result<(), NotesError> {
        self.delete_in_on_issue(class, id, deadline, || {})
    }

    fn delete_in_on_issue(
        &self,
        class: Code,
        id: &str,
        deadline: Instant,
        issued: impl FnOnce(),
    ) -> Result<(), NotesError> {
        let event = || delete(self.process.pid(), named(class, id)?);
        self.exchange_on_issue(event(), deadline.min(Instant::now() + ONE_NOTE), issued)?;
        Ok(())
    }

    fn note_property(&self, id: &str, key: Code, deadline: Instant) -> Result<Desc, NotesError> {
        self.read_property(|| named(NOTE, id), key, deadline)
    }

    fn text_column(
        &self,
        subjects: impl FnOnce() -> Result<Desc, i32>,
        key: Code,
        deadline: Instant,
    ) -> Result<Vec<String>, NotesError> {
        self.column(subjects, key, deadline, desc_text)
    }

    fn column<T>(
        &self,
        subjects: impl FnOnce() -> Result<Desc, i32>,
        key: Code,
        deadline: Instant,
        decode: impl FnMut(Desc) -> Result<T, NotesError>,
    ) -> Result<Vec<T>, NotesError> {
        items(&self.read_property(subjects, key, deadline)?, decode)
    }

    fn read_property(
        &self,
        subject: impl FnOnce() -> Result<Desc, i32>,
        key: Code,
        deadline: Instant,
    ) -> Result<Desc, NotesError> {
        let event = || get(self.process.pid(), property(subject()?, key)?);
        direct(&self.exchange(event(), deadline)?)
    }

    fn exchange(&self, event: Result<Desc, i32>, deadline: Instant) -> Result<Desc, NotesError> {
        self.exchange_on_issue(event, deadline, || {})
    }

    fn exchange_on_issue(
        &self,
        event: Result<Desc, i32>,
        deadline: Instant,
        issued: impl FnOnce(),
    ) -> Result<Desc, NotesError> {
        if let Some(error) = self.send_error.get() {
            return Err(error);
        }
        let event = event.map_err(|_| NotesError::Build)?;
        self.process.same_process()?;
        let ticks = Ticks::within(remaining(deadline)?).ok_or(NotesError::Expired)?;
        let reply = match event.send(ticks, self.may_ask, || {
            issued();
            Ok::<_, SendError>(())
        }) {
            Ok(reply) => reply,
            Err(error) => {
                // This handle never sends again after it loses a reply.
                let error = match error {
                    SendError::TimedOut => NotesError::Unanswered,
                    SendError::Closed => NotesError::Unavailable,
                    SendError::Status(n) => NotesError::Send(n),
                };
                self.send_error.set(Some(error));
                return Err(error);
            }
        };
        native::reply_status(&reply).map_err(|error| match error {
            ReplyError::Status(n) => NotesError::Reply(n),
            ReplyError::Malformed => NotesError::BadReply,
        })?;
        Ok(reply)
    }
}

fn direct(reply: &Desc) -> Result<Desc, NotesError> {
    reply.get(DIRECT).map_err(|_| NotesError::BadReply)
}

fn items<T>(
    answer: &Desc,
    mut decode: impl FnMut(Desc) -> Result<T, NotesError>,
) -> Result<Vec<T>, NotesError> {
    answer
        .items()
        .ok_or(NotesError::BadReply)?
        .map(|item| decode(item.ok_or(NotesError::BadReply)?))
        .collect()
}

fn desc_text(desc: Desc) -> Result<String, NotesError> {
    desc.as_text().ok_or(NotesError::BadReply)
}

fn unix_time(desc: Desc) -> Result<i64, NotesError> {
    desc.as_unix_second().ok_or(NotesError::BadReply)
}

fn object_id(desc: &Desc, class: Code) -> Result<String, NotesError> {
    specifier(desc)
        .filter(|(kind, id)| *kind == class && !id.is_empty())
        .map(|(_, id)| id)
        .ok_or(NotesError::BadReply)
}

fn container_desc(container: Option<&Container>) -> Result<Desc, i32> {
    match container {
        Some(Container::Account(id)) => named(ACCOUNT, id),
        Some(Container::Folder(id)) => named(FOLDER, id),
        None => root(),
    }
}

fn container_value(desc: Desc) -> Result<Option<Container>, NotesError> {
    if desc.is_missing() || desc.kind() == native::NULL {
        return Ok(None);
    }
    match specifier(&desc) {
        Some((kind, id)) if kind == ACCOUNT => Ok(Some(Container::Account(id))),
        Some((kind, id)) if kind == FOLDER => Ok(Some(Container::Folder(id))),
        _ => Err(NotesError::BadReply),
    }
}
