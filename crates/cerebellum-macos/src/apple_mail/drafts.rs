//! Questions about the messages in Mail's drafts. They change nothing in Mail.

use super::inbox::MAX_TEXT_BYTES;
use super::native::{Desc, INTEGER};
use super::{direct, wire, EventWindow, MailError, MailProcess};

impl MailProcess {
    /// Mail's number of every message in the drafts of all accounts.
    pub fn draft_numbers(&self, window: &mut EventWindow) -> Result<Vec<i32>, MailError> {
        wire::numbers_of_every(self.plain_exchange(window, numbers_event(self.pid)))
    }

    /// The text that the draft with this number shows. A reply shows the whole
    /// original as well, so Mail may take all the time of `window` for it.
    pub fn draft_content(
        &self,
        window: &mut EventWindow,
        number: i32,
    ) -> Result<String, MailError> {
        let limit = window.remaining();
        let event = content_event(self.pid, number);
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

pub(super) fn content_event(pid: i32, number: i32) -> Result<Desc, i32> {
    let number = Desc::data(INTEGER, &number.to_ne_bytes())?;
    let draft = Desc::object(wire::MESSAGE, drafts()?, wire::ID, number)?;
    // Without the asked-for type, Mail may answer with styled text.
    wire::read_text(pid, wire::property(draft, wire::CONTENT)?)
}
