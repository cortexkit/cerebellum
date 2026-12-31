//! One message that the attended programs make in the real Apple Mail with the
//! commands' own code. It leaves out what only a call of an agent has: the
//! permission, the rules and the approval. The programs have their own checks.

use std::sync::MutexGuard;

use cerebellum_ability::app_command::{decode, AppCommand, CommandArgs};
use cerebellum_macos::apple_mail::{MailProcess, OutgoingMessage};

use crate::mail_handoffs::{Registry, Signal};

use super::super::{native::Native, *};

/// A call of an agent has longer. The programs do checks of their own in between.
const CALL: Duration = Duration::from_secs(5 * 60);

/// Gets the number of a finished outgoing message right before it is sent. After
/// an error the message isn't sent.
pub type BeforeSend = Box<dyn FnMut(i32) -> Result<(), String> + Send>;

/// Outlives the adapter, which the command uses up.
#[derive(Default)]
#[cfg_attr(
    not(mail_address_reviewed),
    allow(dead_code, reason = "only a reply needs more than the events")
)]
pub(super) struct Seen {
    pub(super) events: Vec<String>,
    /// How long all events took together.
    pub(super) time: Duration,
    /// How many files the message had when it was read back last.
    pub(super) files: Option<u32>,
}

/// The commands' adapter, with a line for each event: its name, what came of it
/// and how long it took. It holds no text and no address.
pub(super) struct Logged {
    native: Native,
    seen: Arc<Mutex<Seen>>,
    before_send: Option<BeforeSend>,
    /// What the message named as its signature after ours was deleted.
    signature: Option<Option<String>>,
}

impl Logged {
    fn new(seen: Arc<Mutex<Seen>>) -> Self {
        Self {
            // A person has started the program and can answer macOS.
            native: Native::which_may_ask(true),
            seen,
            before_send: None,
            signature: None,
        }
    }

    #[cfg(mail_address_reviewed)]
    pub(super) fn watched(seen: Arc<Mutex<Seen>>, before_send: BeforeSend) -> Self {
        Self {
            before_send: Some(before_send),
            ..Self::new(seen)
        }
    }

    fn seen(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn log<T>(
        &mut self,
        name: &str,
        time: &mut Window,
        call: impl FnOnce(&mut Native, &mut Window) -> Result<T, MailError>,
    ) -> Result<T, MailError> {
        let result = call(&mut self.native, time);
        let shown = match &result {
            Ok(_) => "ok".to_owned(),
            Err(error) => {
                let detail = time.detail.take();
                format!("FAILED: {}", detail.unwrap_or_else(|| format!("{error:?}")))
            }
        };
        let mut seen = self.seen();
        seen.time += time.spent;
        let spent = time.spent.as_millis();
        seen.events.push(format!("{name}: {shown}, {spent} ms"));
        drop(seen);
        result
    }
}

impl Adapter for Logged {
    type Message = OutgoingMessage;
    const MAKE_TIMEOUT: Duration = Native::MAKE_TIMEOUT;
    const EVENT_TIMEOUT: Duration = Native::EVENT_TIMEOUT;
    const READ_BACK_TIMEOUT: Duration = Native::READ_BACK_TIMEOUT;
    const ACCOUNTS_TIMEOUT: Duration = Native::ACCOUNTS_TIMEOUT;
    const COMMIT_TIMEOUT: Duration = Native::COMMIT_TIMEOUT;

    fn text_lock(&self) -> Arc<Mutex<()>> {
        self.native.text_lock()
    }

    fn worker_threads(&mut self, deadline: Instant) -> Option<Threads> {
        self.native.worker_threads(deadline)
    }

    fn rebind(&mut self) {
        self.native.rebind();
    }

    #[cfg(all(mail_reviewed, any(test, target_os = "macos")))]
    fn run(&self) -> Option<crate::mail_leftovers::Run> {
        self.native.run()
    }

    fn accounts(&mut self, time: &mut Window) -> Result<Vec<Account>, MailError> {
        self.log("read the accounts", time, |mail, time| mail.accounts(time))
    }

    fn make(&mut self, time: &mut Window) -> Result<Self::Message, MailError> {
        self.log("make", time, |mail, time| mail.make(time))
    }

    #[cfg(mail_address_reviewed)]
    fn reply(&mut self, time: &mut Window, original: u64) -> Result<Self::Message, MailError> {
        self.log("reply", time, |mail, time| mail.reply(time, original))
    }

    #[cfg(mail_address_reviewed)]
    fn drafts(&mut self, time: &mut Window) -> Result<Vec<i32>, MailError> {
        self.log("list the drafts", time, |mail, time| mail.drafts(time))
    }

    #[cfg(mail_address_reviewed)]
    fn draft_head(&mut self, time: &mut Window, number: i32) -> Result<DraftHead, MailError> {
        self.log("read whose a new draft is", time, |mail, time| {
            mail.draft_head(time, number)
        })
    }

    #[cfg(mail_address_reviewed)]
    fn draft_text(&mut self, time: &mut Window, number: i32) -> Result<String, MailError> {
        let text = self.log("read a new draft", time, |mail, time| {
            mail.draft_text(time, number)
        });
        // Mail can list a draft before it has all of its text. Only made-up emails
        // are in this Mail, so the text may stand in the log.
        if let Ok(text) = &text {
            let begins: String = text.chars().take(60).collect();
            let length = text.chars().count();
            let event = format!("  draft {number}, {length} characters: {begins:?}");
            self.seen().events.push(event);
        }
        text
    }

    fn set(
        &mut self,
        time: &mut Window,
        target: &mut Self::Message,
        field: Set<'_>,
    ) -> Result<(), MailError> {
        let name = match field {
            Set::Sender(_) => "set the sender",
            Set::Subject(_) => "set the subject",
            Set::Recipient(_) => "add a recipient",
        };
        self.log(name, time, |mail, time| mail.set(time, target, field))
    }

    fn signature_names(&mut self, time: &mut Window) -> Result<Vec<String>, MailError> {
        self.log("list the signatures", time, |mail, time| {
            mail.signature_names(time)
        })
    }

    fn make_signature(
        &mut self,
        time: &mut Window,
        name: &str,
        text: &str,
    ) -> Result<(), MailError> {
        self.log("make the signature", time, |mail, time| {
            mail.make_signature(time, name, text)
        })
    }

    fn signature_text(&mut self, time: &mut Window, name: &str) -> Result<String, MailError> {
        self.log("read the signature's text", time, |mail, time| {
            mail.signature_text(time, name)
        })
    }

    fn delete_signature(&mut self, time: &mut Window, name: &str) -> Result<(), MailError> {
        self.signature = None;
        self.log("delete the signature", time, |mail, time| {
            mail.delete_signature(time, name)
        })
    }

    fn set_message_signature(
        &mut self,
        time: &mut Window,
        target: &mut Self::Message,
        name: &str,
    ) -> Result<(), MailError> {
        self.log("set the message's signature", time, |mail, time| {
            mail.set_message_signature(time, target, name)
        })
    }

    fn message_signature(
        &mut self,
        time: &mut Window,
        target: &mut Self::Message,
    ) -> Result<Option<String>, MailError> {
        let name = self.log("read the message's signature", time, |mail, time| {
            mail.message_signature(time, target)
        });
        self.signature = name.as_ref().ok().cloned();
        name
    }

    fn read_back(
        &mut self,
        time: &mut Window,
        target: &mut Self::Message,
    ) -> Result<ReadBack, MailError> {
        let read = self.log("read the message back", time, |mail, time| {
            mail.read_back(time, target)
        })?;
        let content = read.content.as_ref();
        let content = content.map_or("not looked at".to_owned(), |text| {
            format!("{} characters", text.chars().count())
        });
        let count = |added: &Option<Vec<String>>| match added {
            Some(addresses) => addresses.len().to_string(),
            None => "unreadable".to_owned(),
        };
        let mut seen = self.seen();
        seen.files = Some(read.attachment_count);
        seen.events.push(format!(
            "  it has {} To, {} Cc, {} Bcc, {} files; content: {content}",
            read.to.len(),
            count(&read.cc),
            count(&read.bcc),
            read.attachment_count
        ));
        drop(seen);
        Ok(read)
    }

    fn save_before_send(
        &mut self,
        time: &mut Window,
        target: &mut Self::Message,
    ) -> Result<(), MailError> {
        self.log("save before sending", time, |mail, time| {
            mail.save_before_send(time, target)
        })
    }

    fn save(
        &mut self,
        time: &mut Window,
        target: &mut Self::Message,
        issue: impl FnOnce() -> Result<Token, MailError>,
    ) -> Result<(), MailError> {
        self.log("save", time, |mail, time| mail.save(time, target, issue))
    }

    fn send<I: FnOnce() -> Result<Token, MailError>>(
        &mut self,
        time: &mut Window,
        target: &mut Self::Message,
        prepare: impl FnOnce() -> Result<I, MailError>,
    ) -> Result<bool, MailError> {
        if let Some(check) = &mut self.before_send {
            if let Err(why) = check(target.id_for_probe()) {
                let line = format!("NOT SENT, the attended program refused: {why}");
                self.seen().events.push(line);
                return Err(MailError::IssueRefused("refused_by_the_attended_program"));
            }
        }
        self.log("send", time, |mail, time| mail.send(time, target, prepare))
    }

    fn id(&mut self, time: &mut Window, target: &mut Self::Message) -> Result<(), MailError> {
        self.log("read the id", time, |mail, time| mail.id(time, target))
    }
}

/// What the message says. The address in `from` must be a sender in Mail.
pub struct Email<'a> {
    pub from: &'a str,
    pub to: &'a [String],
    pub subject: &'a str,
    pub body: &'a str,
    /// Whether it is to be sent. Otherwise it is saved as a draft.
    pub send: bool,
}

/// What a message says about its signature.
#[derive(Debug, PartialEq, Eq)]
pub enum SignatureNamed {
    /// The question wasn't asked or not answered.
    NotRead,
    None,
    /// The temporary one, although it was deleted.
    Temporary,
    Other(String),
}

/// What programs made in one run of Mail, by the reading that the commands use.
pub struct Made {
    /// How many messages. Only Mail's restart brings it back to 0.
    pub messages: u32,
    /// Whether a silent Mail is silent because of them.
    pub used_up: bool,
}

/// If macOS doesn't tell, the error is how long this tried to get the reading that
/// is missing. This sends Mail nothing. It reads twice and takes the lower number,
/// because Mail's own work raises it for a moment.
pub fn made_by_programs(mail: &MailProcess) -> Result<Made, Duration> {
    let read = || {
        let started = std::time::Instant::now();
        // Longer than a reading ever tries.
        let read = mail.worker_threads(started + Duration::from_secs(1));
        read.map(crate::mail_threads::from_native)
            .ok_or_else(|| started.elapsed())
    };
    let first = read()?;
    std::thread::sleep(BETWEEN_READINGS);
    let second = read()?;
    Ok(Made {
        messages: first.blocked.min(second.blocked),
        used_up: first.used_up() && second.used_up(),
    })
}

/// How many temporary signatures Mail has now.
pub fn temporary_signatures() -> Result<usize, String> {
    let mut mail = Native::which_may_ask(true);
    let mut budget = Budget {
        deadline: Instant::now() + Native::EVENT_TIMEOUT * 5,
        remaining: Native::EVENT_TIMEOUT,
    };
    let names = budget
        .event(|time| mail.signature_names(time))
        .map_err(|error| why(error.refusal()))?;
    Ok(names.iter().filter(|name| text::is_leftover(name)).count())
}

/// Call `build` and `complete`, then `send` or `save`.
pub struct CommandMessage {
    work: Work<Logged>,
    sender: Option<Sender>,
    refused: Option<Value>,
}

fn why(refusal: Refusal) -> String {
    match refusal.cause {
        Some(cause) => format!("{}, {cause}", refusal.code),
        None => refusal.code.to_owned(),
    }
}

impl CommandMessage {
    pub fn new(email: &Email<'_>) -> Result<Self, String> {
        let input = json!({
            "from": email.from, "to": email.to, "subject": email.subject, "body": email.body,
        });
        let Ok(CommandArgs::MailCreateDraft(draft)) =
            decode(AppCommand::MailCreateDraft, input.to_string().as_bytes())
        else {
            return Err("the commands don't take this input".into());
        };
        let command = if email.send {
            Command::Send
        } else {
            Command::CreateDraft
        };
        let deadline = Instant::now() + CALL;
        // No note on disk: the program looks itself what is left.
        let temporary = Arc::new(Temporary::new(Arc::default()));
        Ok(Self {
            work: Work::new(
                Logged::new(Arc::default()),
                draft,
                command,
                deadline,
                temporary,
            ),
            sender: None,
            refused: None,
        })
    }

    /// Read the accounts, make the message with its text and read it back.
    pub fn build(&mut self) -> Result<(), String> {
        self.try_to_build().map_err(|refusal| {
            self.refused = Some(refusal.reply());
            why(refusal)
        })
    }

    fn try_to_build(&mut self) -> Result<(), Refusal> {
        let work = &mut self.work;
        work.check_can_make()?;
        let accounts = work.reread_accounts()?;
        let sender = Sender::resolve(&accounts, work.draft.from())?;
        let sender = self.sender.insert(sender);
        work.make_and_set(None, &Default::default(), sender, Work::check_can_make)
            .and_then(|()| work.read_back(sender))
    }

    /// What the Fonso would get after `build` failed, if nothing was made yet.
    pub fn refusal(&self) -> Option<&Value> {
        self.refused.as_ref().filter(|_| !self.may_be_left())
    }

    /// Everything else before the last event: the second reading of the
    /// accounts, the Save of a message that is to be sent, and the last look at
    /// the message.
    pub fn complete(&mut self) -> Result<(), String> {
        let Some(sender) = &self.sender else {
            return Err("the message isn't built".into());
        };
        let work = &mut self.work;
        work.reread_accounts()
            .and_then(|accounts| sender.check(&accounts))
            .and_then(|()| match work.command {
                Command::Send => work.issue_save_before_send(),
                Command::CreateDraft => Ok(()),
            })
            .and_then(|()| work.check_before_commit(None, sender))
            .map_err(why)
    }

    /// Whether the message had a copy for the sender at the last look at it. The
    /// command says so in its reply.
    pub fn copy_to_sender(&self) -> bool {
        self.work.copied
    }

    /// Which signature the message named after ours was deleted.
    pub fn signature_after_deletion(&self) -> SignatureNamed {
        match &self.work.adapter.signature {
            None => SignatureNamed::NotRead,
            Some(None) => SignatureNamed::None,
            Some(Some(name)) if text::is_leftover(name) => SignatureNamed::Temporary,
            Some(Some(name)) => SignatureNamed::Other(name.clone()),
        }
    }

    /// `Ok(true)` when Mail accepted the message for sending. Otherwise it may
    /// have gone out all the same.
    pub fn send(&mut self) -> Result<bool, String> {
        self.issue(|adapter, time, target| adapter.send(time, target, || Ok(|| Ok(token()))))
    }

    pub fn save(&mut self) -> Result<(), String> {
        self.issue(|adapter, time, target| adapter.save(time, target, || Ok(token())))?;
        self.issue(|adapter, time, target| adapter.id(time, target))
    }

    fn issue<T>(
        &mut self,
        event: impl FnOnce(&mut Logged, &mut Window, &mut OutgoingMessage) -> Result<T, MailError>,
    ) -> Result<T, String> {
        let Work {
            adapter,
            budget,
            message: Some(target),
            ..
        } = &mut self.work
        else {
            return Err("there is no message".into());
        };
        budget
            .event(|time| event(adapter, time, target))
            .map_err(|error| why(error.refusal()))
    }

    /// The id Mail gave the message. This asks Mail nothing.
    pub fn id(&self) -> Option<i32> {
        self.work
            .message
            .as_ref()
            .map(OutgoingMessage::id_for_probe)
    }

    /// Whether Mail may keep the message as a draft, because nothing can remove
    /// it.
    pub fn may_be_left(&self) -> bool {
        self.work.make_issued
    }

    /// A line for each event since the last call.
    pub fn events(&mut self) -> Vec<String> {
        std::mem::take(&mut self.work.adapter.seen().events)
    }
}

/// No withdrawal runs in an attended program, so nothing waits for this.
fn token() -> Token {
    Registry::default().register("", Signal::default(), None)
}
