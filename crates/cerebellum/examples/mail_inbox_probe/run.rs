//! Checks the surroundings, asks Mail about its inbox and writes the report.

use std::cell::Cell;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

use cerebellum::{mail_address_desk::assigned, mail_desk};
use cerebellum_macos::apple_mail::inbox_probe::{
    AccountField, MailField, Mails, Question, RawValue,
};
use cerebellum_macos::apple_mail::{open_events_for_attended_check, MailError, MailProcess};

#[cfg(mail_address_reviewed)]
use crate::answers::Answers;
use crate::decode::{self, Reply, Value};
use crate::guard::{has_room, held_back, only_the_made_up_account, ADDRESS};
use crate::ids::{self, Ids};
use crate::order::{direction, newest_end, End, Tag};
#[cfg(mail_address_reviewed)]
use crate::restart_case::Case;
use crate::signatures::Signatures;
use crate::source;
use crate::source_calls::{calls_path, simple_name, Source};
use crate::stats;

const REPORTS: &str = "/tmp/cereb-desk";
const RUNS: usize = 30;
const DEADLINE: Duration = Duration::from_secs(10);
/// For questions that aren't measured. The first one may have to wait until
/// the person has answered the permission question.
const PATIENT: Duration = Duration::from_secs(120);
/// After this many runs without an answer in time, more would only cost time.
const DEADLINES_BEFORE_STOP: usize = 3;
const LONGEST_MEASUREMENT: Duration = Duration::from_secs(120);
/// AppleEvent timeout, as Mail's side or the event manager reports it.
const TIMED_OUT: i32 = -1712;

/// How long to watch what Mail does after it didn't answer the first question.
const WATCHING: Duration = Duration::from_secs(20);

const REFUSED: u8 = 2;
/// mail-kit.sh stops at this instead of starting Mail again.
const PERMISSION_ASKED: u8 = 3;
/// mail-kit.sh starts Mail again: it has made too many messages for programs.
const USED_UP: u8 = 4;
const USAGE: &str = "usage: mail_inbox_probe --report /tmp/cereb-desk/run-NAME.log COMMAND
  accounts                       check that only the made-up account exists
  assigned                       measure a checked assigned page and open
  wait-synced COUNT SECONDS      wait until Mail shows the whole inbox
  wait-exactly COUNT SECONDS     the same, but not one mail may be missing
  measure                        all speed measurements
  parallel                       one mail for each event, several events at a time
  soak COUNT AT-ONCE             the reader's questions, and what happened around slow answers
  filters                        what Mail's own filters over the inbox cost
  order                          how Mail orders the inbox
  save-ids NAME                  remember the ids of the newest and oldest mails
  compare-ids NAME               compare them with the ids now
  reply-check                    Mail's settings, and whether replies may be sent
  reply-clean                    close outgoing messages and empty the outbox
  reply CASE                     reply to the made-up mail of this case
  reply-outbox                   what happens to a message that waits
  text CASE                      get a text into a message in one way
  product NAME                   send or save a text with the commands' own code
  text-format-back               undo a change of Mail's format for messages
  source STEP list               all pages of the reader for one address
  source STEP get ID...          mails by their ids
  source STEP check [CURSOR]     look for new mail
  source STEP read-states ID...  Mail's own read state, by Message-ID
  source STEP closed ID          all three while Mail is closed
  answers ready                  wait until Mail makes a message quickly
  answers reply NAME...          let messages.reply answer the mails of these cases
  answers open NAME              the same while another outgoing message is open
  answers moved NAME             the same for a mail that leaves the inbox meanwhile
  answers end                    what is left in Mail after all replies
  signatures begin               remember the signatures, and make two of the person's own
  signatures choose none|own|random  what Mail gives a new message by itself
  signatures plant               put an old temporary signature of ours into the list
  signatures message NAME        send a new message that the commands didn't make
  signatures reply NAME          the same for a reply to the made-up mail of this case
  signatures back                put the signatures back as they were
  limit NAME                     fill Mail up to its limit of messages, and ask the
                                 commands and the reader what they say then
  restart NAME CASE              fill Mail up to where the commands stop, and see whether an
                                 allowed reply restarts it: works, window, front or outbox
  room COUNT                     whether COUNT more messages keep Mail far from it
  quit-mail                      ask Mail to quit";

pub enum Stop {
    /// Nothing was asked, or only what the refusal names.
    Refused(String),
    /// macOS waits for a person to allow the events, so none reaches Mail.
    PermissionAsked,
    /// Mail has to be started again before a program makes more messages.
    UsedUp(String),
    Failed(String),
}

impl From<io::Error> for Stop {
    fn from(error: io::Error) -> Self {
        Self::Failed(format!("could not write the results: {error}"))
    }
}

pub type Outcome<T> = Result<T, Stop>;

pub fn failed<T>(text: impl Into<String>) -> Outcome<T> {
    Err(Stop::Failed(text.into()))
}

pub fn run() -> ExitCode {
    let (code, text) = match checked_run() {
        Ok(()) => return ExitCode::SUCCESS,
        Err(Stop::Refused(text)) => (ExitCode::from(REFUSED), format!("REFUSED: {text}")),
        Err(Stop::PermissionAsked) => (
            ExitCode::from(PERMISSION_ASKED),
            "FAILED: Mail gets no questions, and macOS is probably asking on the screen whether \
             this program may control Mail"
                .into(),
        ),
        Err(Stop::UsedUp(text)) => (ExitCode::from(USED_UP), text),
        Err(Stop::Failed(text)) => (ExitCode::FAILURE, format!("FAILED: {text}")),
    };
    let _ = writeln!(io::stderr(), "{text}");
    code
}

pub fn virtual_machine() -> bool {
    Command::new("/usr/sbin/sysctl")
        .args(["-n", "kern.hv_vmm_present"])
        .output()
        .is_ok_and(|answer| answer.status.success() && answer.stdout.trim_ascii() == b"1")
}

fn checked_run() -> Outcome<()> {
    let refuse = |text: &str| Err(Stop::Refused(text.into()));
    if !virtual_machine() {
        return refuse("this is not a virtual machine, so its mail may be private");
    }
    if !mail_desk::attended_run_ready() {
        return refuse("set CK_DESK_PROBE_APPROVED=1 and a private XDG_DATA_HOME");
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let ["--report", report, command @ ..] = &args[..] else {
        return refuse(USAGE);
    };
    let Some(report) = report_path(report) else {
        return refuse("the report must be /tmp/cereb-desk/run-NAME.log");
    };
    let command = match command {
        ["accounts"] => Step::Accounts,
        ["assigned"] => Step::Assigned,
        [wait @ ("wait-synced" | "wait-exactly"), count, seconds] => {
            match (count.parse(), seconds.parse()) {
                (Ok(count), Ok(seconds)) => Step::WaitSynced {
                    count,
                    limit: Duration::from_secs(seconds),
                    exactly: *wait == "wait-exactly",
                },
                _ => return refuse(USAGE),
            }
        }
        ["measure"] => Step::Measure,
        ["parallel"] => Step::Parallel,
        ["soak", count, at_once] => match (count.parse(), at_once.parse()) {
            (Ok(count @ 1..), Ok(at_once @ 1..=16)) => Step::Soak(count, at_once),
            _ => return refuse(USAGE),
        },
        ["filters"] => Step::Filters,
        ["order"] => Step::Order,
        ["save-ids", name] => match id_file(name) {
            Some(path) => Step::SaveIds(path),
            None => return refuse(USAGE),
        },
        ["compare-ids", name] => match id_file(name) {
            Some(path) => Step::CompareIds(path),
            None => return refuse(USAGE),
        },
        ["reply-check"] => Step::ReplyCheck,
        ["reply-clean"] => Step::ReplyClean,
        ["reply", name] => Step::Reply(name),
        ["reply-outbox"] => Step::ReplyOutbox,
        ["text", name] => Step::Text(name),
        ["product", name] if simple_name(name) => Step::Product(name),
        ["text-format-back"] => Step::TextFormatBack,
        ["source", source @ ..] => match Source::read(source).zip(calls_path(report)) {
            Some((source, calls)) => Step::Source(source, calls),
            None => return refuse(USAGE),
        },
        #[cfg(mail_address_reviewed)]
        ["answers", answers @ ..] => match Answers::read(answers) {
            Some(answers) => Step::Answers(answers),
            None => return refuse(USAGE),
        },
        #[cfg(not(mail_address_reviewed))]
        ["answers", ..] => return refuse("this program was built without messages.reply"),
        ["signatures", signatures @ ..] => match Signatures::read(signatures) {
            Some(signatures) => Step::Signatures(signatures),
            None => return refuse(USAGE),
        },
        #[cfg(mail_address_reviewed)]
        ["limit", name] if simple_name(name) => Step::Limit(name),
        #[cfg(not(mail_address_reviewed))]
        ["limit", _] => return refuse("this program was built without messages.reply"),
        #[cfg(mail_address_reviewed)]
        ["restart", name, case] if simple_name(name) => match Case::read(case) {
            Some(case) => Step::Restart(name, case),
            None => return refuse(USAGE),
        },
        #[cfg(not(mail_address_reviewed))]
        ["restart", ..] => return refuse("this program was built without messages.reply"),
        ["room", count] => match count.parse() {
            Ok(count) => Step::Room(count),
            Err(_) => return refuse(USAGE),
        },
        ["quit-mail"] => Step::Quit,
        _ => return refuse(USAGE),
    };
    let report = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(report)?;

    open_events_for_attended_check();
    let process = match MailProcess::running(Instant::now() + PATIENT) {
        Ok(process) => process,
        Err(MailError::NotRunning) => match &command {
            Step::Source(source, calls) if source.needs_mail_closed() => {
                return source::with_mail_closed(source, calls)
            }
            _ => return failed("Mail is not running"),
        },
        Err(error) => return failed(format!("Mail could not be identified: {error:?}")),
    };
    let mut probe = Probe { process, report };
    if let Step::Assigned = command {
        return probe.measure_assigned();
    }
    // Answered without asking Mail, which may answer nobody.
    if let Step::Room(count) = command {
        return probe.check_room(count);
    }
    probe.events_reach_mail()?;
    probe.only_the_made_up_account()?;
    match command {
        Step::Accounts => Ok(()),
        Step::Assigned => unreachable!("handled without prompting"),
        Step::WaitSynced {
            count,
            limit,
            exactly,
        } => probe.wait_synced(count, limit, exactly),
        Step::Measure => probe.measure_all(),
        Step::Parallel => probe.measure_parallel(),
        Step::Soak(count, at_once) => probe.soak(count, at_once),
        Step::Filters => probe.measure_filters(),
        Step::Order => probe.describe_order(),
        Step::SaveIds(path) => probe.save_ids(&path),
        Step::CompareIds(path) => probe.compare_ids(&path),
        Step::ReplyCheck => probe.check_replies(),
        Step::ReplyClean => probe.clean_replies(),
        Step::Reply(name) => probe.reply_case(name),
        Step::ReplyOutbox => probe.reply_outbox(),
        Step::Text(name) => probe.text_case(name),
        Step::Product(name) => probe.product_case(name),
        Step::TextFormatBack => probe.put_format_back(),
        Step::Source(source, calls) => probe.read_for_one_address(&source, &calls),
        #[cfg(mail_address_reviewed)]
        Step::Answers(answers) => probe.answers(&answers),
        Step::Signatures(signatures) => probe.signatures(&signatures),
        #[cfg(mail_address_reviewed)]
        Step::Limit(name) => probe.limit_case(name),
        #[cfg(mail_address_reviewed)]
        Step::Restart(name, case) => probe.restart_case(name, case),
        Step::Room(count) => probe.check_room(count),
        Step::Quit => probe.quit_mail(),
    }
}

enum Step<'a> {
    Accounts,
    Assigned,
    WaitSynced {
        count: usize,
        limit: Duration,
        exactly: bool,
    },
    Measure,
    Parallel,
    Soak(usize, usize),
    Filters,
    Order,
    SaveIds(PathBuf),
    CompareIds(PathBuf),
    ReplyCheck,
    ReplyClean,
    Reply(&'a str),
    ReplyOutbox,
    Text(&'a str),
    Product(&'a str),
    TextFormatBack,
    /// The reader for one address, and the file for its answers.
    Source(Source<'a>, PathBuf),
    #[cfg(mail_address_reviewed)]
    Answers(Answers<'a>),
    Signatures(Signatures<'a>),
    #[cfg(mail_address_reviewed)]
    Limit(&'a str),
    #[cfg(mail_address_reviewed)]
    Restart(&'a str, Case),
    Room(u32),
    Quit,
}

fn report_path(path: &str) -> Option<&Path> {
    let name = path.strip_prefix(REPORTS)?.strip_prefix("/run-")?;
    simple_name(name.strip_suffix(".log")?).then_some(Path::new(path))
}

/// A file in the private folder of this run, whose checks have passed.
fn id_file(name: &str) -> Option<PathBuf> {
    let folder = PathBuf::from(std::env::var_os("XDG_DATA_HOME")?);
    simple_name(name).then(|| folder.join(format!("{name}.ids")))
}

pub fn reply(raw: RawValue) -> Reply {
    Reply {
        kind: raw.kind,
        bytes: raw.bytes,
        items: raw.items.into_iter().map(reply).collect(),
    }
}

/// The outcome of one run, which is one event or several one after another.
pub struct Run {
    elapsed: Duration,
    bytes: usize,
    pub result: Result<Vec<Value>, MailError>,
}

impl Run {
    fn hit_deadline(&self) -> bool {
        self.result.as_ref().is_err_and(|error| late(*error))
    }
}

/// Whether an event failed because its answer didn't come in time.
pub fn late(error: MailError) -> bool {
    matches!(
        error,
        MailError::Transport(TIMED_OUT) | MailError::Reply(TIMED_OUT) | MailError::Expired
    )
}

/// All runs of one measurement.
struct Measured {
    times: Vec<Duration>,
    complete: bool,
}

/// One generated mail as Mail lists it.
struct Listed {
    id: i32,
    tag: Option<Tag>,
    received: i64,
}

pub struct Probe {
    pub process: MailProcess,
    pub report: File,
}

const ALL_FIELDS: [(MailField, &str); 7] = [
    (MailField::Id, "id"),
    (MailField::MessageId, "message id"),
    (MailField::Received, "date received"),
    (MailField::Junk, "junk state"),
    (MailField::Deleted, "deleted state"),
    (MailField::To, "To addresses"),
    (MailField::Cc, "Cc addresses"),
];
const DECIDING_FIELDS: [MailField; 3] = [MailField::Id, MailField::To, MailField::Cc];

/// Check that a range answer holds one usable entry for each mail.
pub fn range_answer(field: MailField, value: &Value, mails: usize) -> Result<(), String> {
    match field {
        MailField::Id => decode::mail_ids(value, mails).map(drop),
        MailField::MessageId | MailField::Headers | MailField::Text => {
            decode::texts(value, mails).map(drop)
        }
        MailField::Received => decode::dates(value, mails).map(drop),
        MailField::Junk | MailField::Deleted => decode::yes_or_nos(value, mails).map(drop),
        MailField::To | MailField::Cc => decode::address_lists(value, mails).map(drop),
    }
}

/// The same check for answers about one mail each.
fn single_answers(field: MailField, values: &[Value]) -> Result<(), String> {
    values.iter().try_for_each(|value| match field {
        MailField::To | MailField::Cc => match decode::addresses(value) {
            Some(_) => Ok(()),
            None => Err(format!("got {} for one mail", decode::shape(value))),
        },
        _ => range_answer(field, &Value::List(vec![value.clone()]), 1),
    })
}

fn mail_count(value: &Value) -> Result<usize, String> {
    decode::int(value)
        .and_then(|count| usize::try_from(count).ok())
        .ok_or_else(|| format!("the count is {}", decode::shape(value)))
}

fn range(first: usize, last: usize) -> Outcome<Mails> {
    match (i32::try_from(first), i32::try_from(last)) {
        (Ok(first), Ok(last)) => Ok(Mails::Range(first, last)),
        _ => failed("the inbox is too large to address"),
    }
}

impl Probe {
    pub fn line(&mut self, text: impl AsRef<str>) -> Outcome<()> {
        Ok(writeln!(self.report, "{}", text.as_ref())?)
    }

    pub fn run_once(&self, questions: &[Question<'_>], deadline: Duration) -> Run {
        let mut run = Run {
            elapsed: Duration::ZERO,
            bytes: 0,
            result: Ok(Vec::with_capacity(questions.len())),
        };
        for question in questions {
            let answer = self.process.ask(*question, deadline);
            run.elapsed += answer.elapsed;
            run.bytes += answer.reply_bytes;
            match (answer.result, &mut run.result) {
                (Ok(raw), Ok(values)) => values.push(reply(raw).value()),
                (Err(error), _) => {
                    run.result = Err(error);
                    break;
                }
                (Ok(_), Err(_)) => break,
            }
        }
        run
    }

    /// Ask one question outside the measurements.
    pub fn get(&self, question: Question<'_>) -> Outcome<Value> {
        match self.run_once(&[question], PATIENT).result {
            Ok(mut values) => Ok(values.remove(0)),
            Err(MailError::Transport(-1743) | MailError::Reply(-1743)) => Err(Stop::Refused(
                "this program may not control Mail; allow it in System Settings > \
                 Privacy & Security > Automation"
                    .into(),
            )),
            Err(error) => failed(format!("Mail did not answer {question:?}: {error:?}")),
        }
    }

    // Checking whether Mail can create more messages also needs this count
    // in builds without the tests for reading mail sent to one address.
    pub fn made(&self) -> Outcome<mail_desk::Made> {
        mail_desk::made_by_programs(&self.process).or_else(|tried| {
            failed(format!(
                "macOS didn't report Mail's worker threads in {} ms of trying",
                tried.as_millis()
            ))
        })
    }

    /// Whether a step that makes this many messages keeps Mail far enough from
    /// the number after which it answers no program any more.
    fn check_room(&mut self, more: u32) -> Outcome<()> {
        let made = self.made()?;
        if has_room(made.messages, more) {
            return Ok(());
        }
        self.line(format!(
            "Programs made {} messages since Mail's start",
            made.messages
        ))?;
        Err(Stop::UsedUp("Mail has no room for more messages".into()))
    }

    fn used_up(&self) -> bool {
        mail_desk::made_by_programs(&self.process).is_ok_and(|made| made.used_up)
    }

    /// Refuse to go on when macOS holds the events back to ask for permission, or
    /// when programs made so many messages that Mail answers none any more. Both
    /// leave Mail at rest without an answer, and only its worker threads tell them
    /// apart. Any other problem is left to the first question that needs its
    /// answer.
    fn events_reach_mail(&self) -> Outcome<()> {
        let unanswered = |patience| {
            let answer = self.process.ask(Question::AppName, patience);
            answer.result.is_err_and(late)
        };
        // At the limit no answer will come, however long this waits.
        let patience = if self.used_up() { WATCHING } else { PATIENT };
        if !unanswered(patience) {
            return Ok(());
        }
        if self.used_up() {
            return Err(Stop::UsedUp(
                "Mail answers no program any more until it is started again".into(),
            ));
        }
        let (started, before) = (Instant::now(), self.process.processor_time());
        let still = unanswered(WATCHING);
        let worked = self.process.processor_time().zip(before);
        let worked = worked.map(|(now, before)| now.saturating_sub(before));
        if still && held_back(started.elapsed(), worked) {
            return Err(Stop::PermissionAsked);
        }
        Ok(())
    }

    fn only_the_made_up_account(&self) -> Outcome<()> {
        let ids = self.get(Question::EveryAccount(AccountField::Id))?;
        let addresses = match decode::texts(&ids, 1) {
            Ok(ids) => Some(self.get(Question::Account(&ids[0], AccountField::Addresses))?),
            Err(_) => None,
        };
        if only_the_made_up_account(&ids, addresses.as_ref()) {
            return Ok(());
        }
        // Say no address here: an unexpected one may be a person's own.
        Err(Stop::Refused(format!(
            "Mail must have exactly one account, with the address {ADDRESS} and no other \
             (accounts: {})",
            decode::shape(&ids)
        )))
    }

    fn measure_assigned(&mut self) -> Outcome<()> {
        let process = self.process;
        self.process = process.never_asking();
        let preflight = assigned::preflight(
            || self.process.permission().ok(),
            || self.only_the_made_up_account().is_ok(),
        )
        .map_err(|refusal| {
            Stop::Refused(
                match refusal {
                    assigned::Refusal::Permission => {
                        "passive permission to control Mail was not confirmed"
                    }
                    // The original check's event error can name a Mail account.
                    assigned::Refusal::Account => {
                        "could not confirm the single synthetic Mail account"
                    }
                }
                .into(),
            )
        })?;
        let result = assigned::measure(process, preflight, DEADLINE)
            .map_err(|reason| Stop::Failed(reason.into()))?;
        self.line(format!(
            "inbox_count={} empty_inbox={} page_count={} page_ms={}",
            result.inbox_count,
            result.inbox_count == 0,
            result.page_count,
            result.page_time.as_millis(),
        ))?;
        if let Some(took) = result.open_time {
            self.line(format!(
                "open_count=1 text_count={} open_ms={}",
                result.text_count,
                took.as_millis()
            ))
        } else {
            self.line("open_count=0")
        }
    }

    // -- measuring

    /// Wait until Mail answers again. An event that hit its deadline is not
    /// cancelled, so without this wait the next measurement would include it.
    fn settle(&mut self) -> Outcome<()> {
        let started = Instant::now();
        while started.elapsed() < 5 * PATIENT {
            if self.run_once(&[Question::AppName], PATIENT).result.is_ok() {
                let seconds = started.elapsed().as_secs_f64();
                return self.line(format!(
                    "    after that deadline Mail answered nothing for another {seconds:.1} s"
                ));
            }
        }
        failed("Mail stopped answering")
    }

    fn measure<'a>(
        &mut self,
        name: &str,
        questions: impl Fn(usize) -> Vec<Question<'a>>,
        check: impl Fn(&[Value]) -> Result<(), String>,
    ) -> Outcome<Measured> {
        let started = Instant::now();
        let (mut times, mut bytes) = (Vec::new(), 0);
        let (mut deadlines, mut errors, mut problem) = (0, 0, None);
        for number in 0..RUNS {
            let run = self.run_once(&questions(number), DEADLINE);
            if run.hit_deadline() {
                // The time counts: leaving it out would hide the worst case.
                times.push(run.elapsed);
                deadlines += 1;
                self.settle()?;
            } else {
                match run.result {
                    Ok(values) => {
                        times.push(run.elapsed);
                        bytes = bytes.max(run.bytes);
                        problem = problem.or(check(&values).err());
                    }
                    Err(error) => {
                        errors += 1;
                        problem = problem.or(Some(format!("{error:?}")));
                    }
                }
            }
            if deadlines == DEADLINES_BEFORE_STOP || started.elapsed() > LONGEST_MEASUREMENT {
                break;
            }
        }
        let mut notes = Vec::new();
        if deadlines > 0 {
            notes.push(format!("{deadlines} hit the deadline"));
        }
        if errors > 0 {
            notes.push(format!("{errors} failed"));
        }
        let complete = deadlines + errors == 0 && problem.is_none();
        notes.push(problem.unwrap_or_else(|| "ok".into()));
        self.line(stats::row(name, &times, bytes, &notes.join(", ")))?;
        Ok(Measured { times, complete })
    }

    /// Repeat a measurement while a second thread keeps asking for the app's
    /// name. Mail answers events on its main thread, which also draws its
    /// windows, so a long wait for the name means that Mail looks stuck.
    fn measure_meanwhile<'a>(
        &mut self,
        name: &str,
        questions: impl Fn(usize) -> Vec<Question<'a>>,
        check: impl Fn(&[Value]) -> Result<(), String>,
    ) -> Outcome<()> {
        let process = self.process;
        let done = AtomicBool::new(false);
        let (measured, waits) = std::thread::scope(|scope| {
            let asking = scope.spawn(|| {
                let (mut times, mut unanswered) = (Vec::new(), 0);
                while !done.load(Ordering::Acquire) {
                    let answer = process.ask(Question::AppName, DEADLINE);
                    times.push(answer.elapsed);
                    unanswered += usize::from(answer.result.is_err());
                    sleep(Duration::from_millis(50));
                }
                (times, unanswered)
            });
            let measured = self.measure(name, questions, check);
            done.store(true, Ordering::Release);
            (measured, asking.join())
        });
        measured?;
        let Ok((times, unanswered)) = waits else {
            return failed("the second question's thread ended early");
        };
        let note = match unanswered {
            0 => "ok".into(),
            count => format!("{count} not answered"),
        };
        self.line(stats::row("    the app's name meanwhile", &times, 0, &note))
    }

    fn measure_all(&mut self) -> Outcome<()> {
        let count = self.inbox_count()?;
        if count < 40 {
            return failed("the inbox needs at least 40 mails");
        }
        self.line(format!("\nInbox with {count} mails in Mail"))?;
        self.line(stats::header())?;
        self.measure(
            "the app's name alone",
            |_| vec![Question::AppName],
            |_| Ok(()),
        )?;
        self.measure_accounts()?;
        self.measure(
            "inbox count",
            |_| vec![Question::InboxCount],
            |values| mail_count(&values[0]).map(drop),
        )?;

        let newest = self.newest_position(count)?;
        let mut deciding = None;
        for size in [20, 100] {
            deciding = Some(self.measure_newest(count, newest, size)?);
        }
        self.measure_direct(count, newest)?;
        self.measure_whole_mails(count, newest)?;
        self.measure_while_asking(count, newest)?;

        if let Some(deciding) = deciding {
            let decision = stats::decision(&deciding.times, deciding.complete);
            self.line(format!(
                "Decision at {count} mails, by the 95% time of ids, To and Cc of the newest 100: \
                 {decision}"
            ))?;
        }
        Ok(())
    }

    fn measure_accounts(&mut self) -> Outcome<()> {
        let id = decode::texts(&self.get(Question::EveryAccount(AccountField::Id))?, 1)
            .map_err(Stop::Failed)?
            .remove(0);
        for (field, label) in [
            (AccountField::Id, "id"),
            (AccountField::Enabled, "enabled state"),
            (AccountField::Addresses, "addresses"),
        ] {
            self.measure(
                &format!("all accounts: {label}"),
                |_| vec![Question::EveryAccount(field)],
                |values| match &values[0] {
                    Value::List(items) if items.len() == 1 => Ok(()),
                    other => Err(format!("got {}", decode::shape(other))),
                },
            )?;
            if field != AccountField::Id {
                self.measure(
                    &format!("one account by its id: {label}"),
                    |_| vec![Question::Account(&id, field)],
                    |_| Ok(()),
                )?;
            }
        }
        Ok(())
    }

    /// Returns the measurement that decides.
    fn measure_newest(&mut self, count: usize, newest: End, size: usize) -> Outcome<Measured> {
        let size = size.min(count);
        let mails = newest_range(count, newest, size)?;
        for (field, label) in ALL_FIELDS {
            self.measure(
                &format!("newest {size}, one event: {label}"),
                |_| vec![Question::Inbox(mails, field)],
                |values| range_answer(field, &values[0], size),
            )?;
        }
        let deciding = self.measure(
            &format!("newest {size}, three events: id, To and Cc"),
            |_| {
                DECIDING_FIELDS
                    .map(|field| Question::Inbox(mails, field))
                    .to_vec()
            },
            |values| {
                DECIDING_FIELDS
                    .iter()
                    .zip(values)
                    .try_for_each(|(field, value)| range_answer(*field, value, size))
            },
        )?;
        let ids = self.get(Question::Inbox(mails, MailField::Id))?;
        let ids = decode::mail_ids(&ids, size).map_err(Stop::Failed)?;
        for (field, label) in &ALL_FIELDS[1..] {
            self.measure(
                &format!("newest {size}, {size} events: {label}"),
                |_| {
                    ids.iter()
                        .map(|id| Question::Inbox(Mails::Id(*id), *field))
                        .collect()
                },
                |values| single_answers(*field, values),
            )?;
        }
        Ok(deciding)
    }

    /// Whether Mail can answer "what is newer than this" itself.
    fn measure_direct(&mut self, count: usize, newest: End) -> Outcome<()> {
        let listed = self.list(newest_range(count, newest, 20)?, 20)?;
        let date = listed.iter().map(|mail| mail.received).min().unwrap_or(0);
        let id = listed.iter().map(|mail| mail.id).min().unwrap_or(0);
        for (label, mails) in [
            (
                "ids of mails received after a date",
                Mails::ReceivedAfter(date),
            ),
            ("ids of mails with a higher id", Mails::IdAbove(id)),
        ] {
            let found = Cell::new(0);
            self.measure(
                &format!("asked directly: {label}"),
                |_| vec![Question::Inbox(mails, MailField::Id)],
                |values| match &values[0] {
                    Value::List(items) => {
                        found.set(items.len());
                        Ok(())
                    }
                    other => Err(format!("got {}", decode::shape(other))),
                },
            )?;
            self.line(format!("    it named {} mails", found.get()))?;
        }
        Ok(())
    }

    fn measure_whole_mails(&mut self, count: usize, newest: End) -> Outcome<()> {
        let size = count.min(100);
        let listed = self.list(newest_range(count, newest, size)?, size)?;
        for (kind, label) in [
            ("small", "small mail"),
            ("html", "HTML-only mail"),
            ("attach", "mail with 1 MB attached"),
        ] {
            // Different mails, because Mail may keep the last one it read.
            let ids: Vec<i32> = listed
                .iter()
                .filter(|mail| mail.tag.as_ref().is_some_and(|tag| tag.kind == kind))
                .map(|mail| mail.id)
                .collect();
            if ids.is_empty() {
                self.line(format!("{label}: none among the newest {size}"))?;
                continue;
            }
            for (field, part) in [(MailField::Headers, "headers"), (MailField::Text, "text")] {
                self.measure(
                    &format!("one {label} by its id: {part}"),
                    |run| vec![Question::Inbox(Mails::Id(ids[run % ids.len()]), field)],
                    |values| match decode::text(&values[0]) {
                        Some(text) if text.trim().is_empty() => Err("an empty text".into()),
                        Some(_) => Ok(()),
                        None => Err(format!("got {}", decode::shape(&values[0]))),
                    },
                )?;
            }
            self.line(format!("    {} different mails, in turn", ids.len()))?;
        }
        Ok(())
    }

    fn measure_while_asking(&mut self, count: usize, newest: End) -> Outcome<()> {
        let size = count.min(100);
        let mails = newest_range(count, newest, size)?;
        self.measure_meanwhile(
            &format!("newest {size}, all seven properties, while asked"),
            |_| {
                ALL_FIELDS
                    .map(|(field, _)| Question::Inbox(mails, field))
                    .to_vec()
            },
            |values| {
                ALL_FIELDS
                    .iter()
                    .zip(values)
                    .try_for_each(|((field, _), value)| range_answer(*field, value, size))
            },
        )?;
        let listed = self.list(mails, size)?;
        let large = listed
            .iter()
            .find(|mail| mail.tag.as_ref().is_some_and(|tag| tag.kind == "attach"));
        if let Some(mail) = large {
            let id = mail.id;
            self.measure_meanwhile(
                "text of a mail with 1 MB attached, while asked",
                |_| vec![Question::Inbox(Mails::Id(id), MailField::Text)],
                |values| single_answers(MailField::Text, values),
            )?;
        }
        Ok(())
    }

    /// Whether Mail answers faster when several events wait at the same time.
    fn measure_parallel(&mut self) -> Outcome<()> {
        const FIELDS: [MailField; 6] = [
            MailField::Id,
            MailField::Received,
            MailField::Junk,
            MailField::To,
            MailField::Cc,
            MailField::MessageId,
        ];
        let count = self.inbox_count()?;
        self.line(format!(
            "\nSeveral events at a time, inbox with {count} mails, newest at position 1"
        ))?;
        self.line(stats::header())?;
        let at = |position: usize| i32::try_from(position).map(Mails::Position);
        for position in [1, 100, 1_000, 5_000, 20_000] {
            if let (true, Ok(mails)) = (position <= count, at(position)) {
                self.measure(
                    &format!("the mail at position {position}, named directly: id"),
                    |_| vec![Question::Inbox(mails, MailField::Id)],
                    |values| single_answers(MailField::Id, values),
                )?;
            }
        }
        // Asked by position, each of 600 questions took 330 ms with 30,000 mails,
        // so only questions by id are worth asking several at a time.
        let ids: Vec<_> = self
            .list(range(1, 100)?, 100)?
            .iter()
            .map(|mail| Mails::Id(mail.id))
            .collect();
        for (what, mails, fields) in [
            ("100 mails by id, To and Cc", &ids, &FIELDS[3..5]),
            ("100 mails by id, six properties", &ids, &FIELDS[..]),
        ] {
            let questions: Vec<_> = mails
                .iter()
                .flat_map(|mails| fields.iter().map(|field| Question::Inbox(*mails, *field)))
                .collect();
            for threads in [1, 4, 8, 16] {
                self.ask_in_parallel(what, &questions, threads)?;
            }
        }
        for (field, what) in [
            (MailField::Id, "ids"),
            (MailField::Received, "dates"),
            (MailField::To, "To addresses"),
        ] {
            self.measure(
                &format!("every mail at once: {what}"),
                |_| vec![Question::Inbox(Mails::Every, field)],
                |values| range_answer(field, &values[0], count),
            )?;
        }
        Ok(())
    }

    fn ask_in_parallel(
        &mut self,
        what: &str,
        questions: &[Question<'static>],
        threads: usize,
    ) -> Outcome<()> {
        const BATCHES: usize = 6;
        let process = self.process;
        let (mut batches, mut single, mut names) = (Vec::new(), Vec::new(), Vec::new());
        let mut failed_events = 0;
        for _ in 0..BATCHES {
            let next = std::sync::atomic::AtomicUsize::new(0);
            let done = AtomicBool::new(false);
            let started = Instant::now();
            let (answers, waits, elapsed) = std::thread::scope(|scope| {
                let asking = scope.spawn(|| {
                    let mut times = Vec::new();
                    while !done.load(Ordering::Acquire) {
                        times.push(process.ask(Question::AppName, DEADLINE).elapsed);
                        sleep(Duration::from_millis(50));
                    }
                    times
                });
                let workers: Vec<_> = (0..threads)
                    .map(|_| {
                        scope.spawn(|| {
                            let mut answers = Vec::new();
                            loop {
                                let at = next.fetch_add(1, Ordering::Relaxed);
                                let Some(question) = questions.get(at) else {
                                    return answers;
                                };
                                let answer = process.ask(*question, DEADLINE);
                                answers.push((answer.elapsed, answer.result.is_ok()));
                            }
                        })
                    })
                    .collect();
                let answers: Vec<_> = workers.into_iter().map(|worker| worker.join()).collect();
                let elapsed = started.elapsed();
                done.store(true, Ordering::Release);
                (answers, asking.join(), elapsed)
            });
            batches.push(elapsed);
            for answers in answers {
                let Ok(answers) = answers else {
                    return failed("a thread that asked Mail ended early");
                };
                failed_events += answers.iter().filter(|(_, ok)| !ok).count();
                single.extend(answers.into_iter().map(|(elapsed, _)| elapsed));
            }
            names.extend(waits.unwrap_or_default());
        }
        let note = format!("{} events, {failed_events} failed", questions.len());
        self.line(stats::row(
            &format!("{what}, {threads} at a time"),
            &batches,
            0,
            &note,
        ))?;
        self.line(stats::row("    each event", &single, 0, "ok"))?;
        self.line(stats::row("    the app's name meanwhile", &names, 0, "ok"))
    }

    // -- order

    pub fn inbox_count(&self) -> Outcome<usize> {
        mail_count(&self.get(Question::InboxCount)?).map_err(Stop::Failed)
    }

    fn list(&self, mails: Mails, size: usize) -> Outcome<Vec<Listed>> {
        let get = |field| self.get(Question::Inbox(mails, field));
        let ids = decode::mail_ids(&get(MailField::Id)?, size);
        let messages = decode::texts(&get(MailField::MessageId)?, size);
        let dates = decode::dates(&get(MailField::Received)?, size);
        match (ids, messages, dates) {
            (Ok(ids), Ok(messages), Ok(dates)) => Ok(ids
                .into_iter()
                .zip(messages)
                .zip(dates)
                .map(|((id, message), received)| Listed {
                    id,
                    tag: Tag::read(&message),
                    received,
                })
                .collect()),
            (Err(problem), ..) | (_, Err(problem), _) | (.., Err(problem)) => {
                failed(format!("a list of mails is not usable: {problem}"))
            }
        }
    }

    fn both_ends(&self, count: usize) -> Outcome<[Vec<Listed>; 2]> {
        let size = count.min(100);
        Ok([
            self.list(range(1, size)?, size)?,
            self.list(range(count + 1 - size, count)?, size)?,
        ])
    }

    pub fn newest_position(&mut self, count: usize) -> Outcome<End> {
        let [first, last] = self.both_ends(count)?.map(|end| numbers(&end));
        if first.is_empty() && last.is_empty() {
            return failed("no mail in the inbox comes from the made-up server");
        }
        Ok(newest_end(&first, &last))
    }

    fn describe_order(&mut self) -> Outcome<()> {
        let count = self.inbox_count()?;
        let size = count.min(100);
        self.line(format!("\nOrder of the inbox with {count} mails"))?;
        let ends = self.both_ends(count)?;
        let highest = ends.iter().flat_map(|end| numbers(end)).max();
        for (listed, label, start) in [(&ends[0], "first", 1), (&ends[1], "last", count + 1 - size)]
        {
            let of =
                |read: fn(&Listed) -> i64| direction(&listed.iter().map(read).collect::<Vec<_>>());
            self.line(format!(
                "  {label} {size} positions: arrival {}, date received {}, id {}",
                direction(&numbers(listed)),
                of(|mail| mail.received),
                of(|mail| mail.id.into()),
            ))?;
            let latest = listed.iter().position(|mail| {
                mail.tag.as_ref().map(|tag| tag.number) == highest && highest.is_some()
            });
            if let Some(index) = latest {
                self.line(format!(
                    "  the mail that arrived last is at position {} of {count}",
                    start + index
                ))?;
            }
        }
        let same = (0..10).try_fold(0, |same, _| {
            let again = self.both_ends(count)?;
            let equal = ends.iter().zip(&again).all(|(one, two)| {
                one.iter()
                    .map(|mail| mail.id)
                    .eq(two.iter().map(|mail| mail.id))
            });
            Ok::<_, Stop>(same + u32::from(equal))
        })?;
        self.line(format!("  the same order in {same} of 10 more readings"))
    }

    // -- steps between measurements

    /// Mail can show slightly fewer mails than the server has, for example
    /// after its junk filter moved some. A count that stays put is then enough,
    /// unless `exactly` says that the next step needs every one of them.
    fn wait_synced(&mut self, expected: usize, limit: Duration, exactly: bool) -> Outcome<()> {
        let started = Instant::now();
        let (mut last, mut since) = (usize::MAX, Instant::now());
        while started.elapsed() < limit {
            let count = self.inbox_count()?;
            // After a new start Mail can answer this one question with an
            // error for a long time, while it answers all others.
            let working = match self.get(Question::BackgroundActivities) {
                Ok(count) => Some(decode::int(&count) != Some(0)),
                Err(Stop::Failed(_)) => None,
                Err(stop) => return Err(stop),
            };
            if count != last || working == Some(true) {
                (last, since) = (count, Instant::now());
            }
            let quiet = since.elapsed();
            let close = !exactly && count <= expected && count * 100 >= expected * 95;
            // Without that answer only a count that stays put says that Mail
            // has nothing more to do, so look for longer.
            let enough = Duration::from_secs(if working.is_none() { 20 } else { 6 });
            if (count == expected && quiet >= enough) || (close && quiet >= Duration::from_secs(60))
            {
                return self.line(format!(
                    "Mail shows {count} of {expected} mails and was quiet after {:.0} s",
                    started.elapsed().as_secs_f64()
                ));
            }
            sleep(Duration::from_secs(2));
        }
        let text = format!("Mail shows {last} of {expected} mails and did not become quiet");
        self.line(&text)?;
        failed(text)
    }

    fn current_ids(&self) -> Outcome<Ids> {
        let count = self.inbox_count()?;
        let size = count.min(100);
        let mut found = Ids::new();
        for mails in [range(1, size)?, range(count + 1 - size, count)?] {
            let ids = decode::mail_ids(&self.get(Question::Inbox(mails, MailField::Id))?, size);
            let messages = decode::texts(
                &self.get(Question::Inbox(mails, MailField::MessageId))?,
                size,
            );
            let ids = ids.map_err(Stop::Failed)?;
            for pair in messages.map_err(Stop::Failed)?.into_iter().zip(ids) {
                if !found.contains(&pair) {
                    found.push(pair);
                }
            }
        }
        Ok(found)
    }

    fn save_ids(&mut self, path: &Path) -> Outcome<()> {
        let ids = self.current_ids()?;
        Ok(std::fs::write(path, ids::write(&ids))?)
    }

    fn compare_ids(&mut self, path: &Path) -> Outcome<()> {
        let Some(before) = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| ids::read(&text))
        else {
            return failed("there are no saved ids with this name");
        };
        let result = ids::compare(&before, &self.current_ids()?);
        self.line(format!(
            "  {} mails: {} kept their id, {} got another, {} not among the newest and oldest \
             100 any more, {} new there, {} old ids now name a different mail",
            before.len(),
            result.same,
            result.changed,
            result.gone,
            result.new,
            result.reused,
        ))
    }

    fn quit_mail(&mut self) -> Outcome<()> {
        // Mail may end before it replies, so only the process says whether it quit.
        let asked = self.process.ask_to_quit(DEADLINE);
        let deadline = Instant::now() + PATIENT;
        while Instant::now() < deadline {
            if matches!(MailProcess::running(deadline), Err(MailError::NotRunning)) {
                return Ok(());
            }
            sleep(Duration::from_millis(500));
        }
        failed(format!("Mail did not quit (its answer: {asked:?})"))
    }
}

fn numbers(listed: &[Listed]) -> Vec<u32> {
    listed
        .iter()
        .filter_map(|mail| mail.tag.as_ref())
        .map(|tag| tag.number)
        .collect()
}

pub fn newest_range(count: usize, newest: End, size: usize) -> Outcome<Mails> {
    match newest {
        End::First => range(1, size),
        End::Last => range(count + 1 - size, count),
    }
}
