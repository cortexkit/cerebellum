//! Questions about the messages in Mail's drafts. They change nothing in Mail.

use super::inbox::MAX_TEXT_BYTES;
use super::{direct, wire, EventWindow, MailError, MailProcess};
use crate::apple_events::native::{Desc, INTEGER};

impl MailProcess {
    /// Mail's number of every message in the drafts of all accounts.
    pub fn draft_numbers(&self, window: &mut EventWindow) -> Result<Vec<i32>, MailError> {
        wire::numbers_of_every(self.plain_exchange(window, numbers_event(self.process.pid())))
    }

    /// The subject of the draft with this number and the addresses in its To.
    pub fn draft_head(
        &self,
        window: &mut EventWindow,
        number: i32,
    ) -> Result<(String, Vec<String>), MailError> {
        let subject = self.plain_exchange(window, subject_event(self.process.pid(), number))?;
        let subject = wire::text_or_nothing(&direct(&subject)?).ok_or(MailError::BadReply)?;
        let to = self.plain_exchange(window, recipients_event(self.process.pid(), number));
        Ok((subject.unwrap_or_default(), wire::texts_of_every(to)?))
    }

    /// The text that the draft with this number shows. A reply shows the whole
    /// original as well, so Mail may take all the time of `window` for it.
    pub fn draft_content(
        &self,
        window: &mut EventWindow,
        number: i32,
    ) -> Result<String, MailError> {
        let limit = window.remaining();
        let event = content_event(self.process.pid(), number);
        let reply = self.exchange(window, limit, false, event, || Ok(|| Ok(())))?;
        direct(&reply)?
            .text_within(MAX_TEXT_BYTES)
            .ok_or(MailError::BadReply)
    }
}

fn drafts() -> Result<Desc, i32> {
    wire::property(wire::root()?, wire::DRAFTS)
}

pub(super) fn numbers_event(pid: i32) -> Result<Desc, i32> {
    let every = wire::all(drafts()?, wire::MESSAGE)?;
    wire::read(pid, wire::property(every, wire::ID)?)
}

fn draft(number: i32) -> Result<Desc, i32> {
    let number = Desc::data(INTEGER, &number.to_ne_bytes())?;
    Desc::object(wire::MESSAGE, drafts()?, wire::ID, number)
}

pub(super) fn subject_event(pid: i32, number: i32) -> Result<Desc, i32> {
    wire::read(pid, wire::property(draft(number)?, wire::SUBJECT)?)
}

pub(super) fn recipients_event(pid: i32, number: i32) -> Result<Desc, i32> {
    let every = wire::all(draft(number)?, wire::TO)?;
    wire::read(pid, wire::property(every, wire::ADDRESS)?)
}

pub(super) fn content_event(pid: i32, number: i32) -> Result<Desc, i32> {
    // Without the asked-for type, Mail may answer with styled text.
    wire::read_text(pid, wire::property(draft(number)?, wire::CONTENT)?)
}
