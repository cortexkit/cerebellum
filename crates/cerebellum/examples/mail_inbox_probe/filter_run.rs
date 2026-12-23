//! Measures what Mail's own filters over the inbox cost, and which filters by
//! recipient it understands. It only reads.
//!
//! A filter can keep Mail busy long after the event has hit its deadline. So a
//! filter over the whole inbox comes after the same filter with a date, and a
//! deadline ends all larger questions of its kind.

use std::time::{Duration, Instant};

use cerebellum_macos::apple_mail::inbox_probe::{
    AddressTest, Filter, FilterAnswer, MailField, MailTest, Mails, Question, RecipientField,
};
use cerebellum_macos::apple_mail::MailError;

use crate::decode::{self, Reply, Value};
use crate::filters::{
    date_for, judge, judge_number, named, Content, Field, Mail, Named, Verdict, Wanted, NOBODY,
    NO_MESSAGE, RARE,
};
use crate::guard::ADDRESS;
use crate::order::End;
use crate::run::{failed, late, newest_range, range_answer, reply as copy, Outcome, Probe, Stop};
use crate::stats;

const RUNS: usize = 5;
/// After a run that took longer than this, another one would only cost time.
const LONG_RUN: Duration = Duration::from_secs(5);
const DEADLINE: Duration = Duration::from_secs(60);
/// How long to wait after a deadline until Mail answers again.
const RECOVERY: Duration = Duration::from_secs(300);
/// After this, only the questions about all mails at once are still asked.
const LONGEST: Duration = Duration::from_secs(90 * 60);
/// The time to read what the answers are compared with.
const LONGEST_READING: Duration = Duration::from_secs(10 * 60);
/// This many of the newest mails are read one by one. The Cc filter needs the
/// most: one in ten generated mails has the account's address in Cc.
const KNOWN: usize = 300;
/// How many other mails that an answer names are read to check it.
const OTHERS: usize = 20;
const LONGEST_CHECK: Duration = Duration::from_secs(30);

/// How a question asks for the mails with a recipient.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    /// A filter over mails that tests their recipients.
    Mails(AddressTest),
    /// A filter over the recipients of mails.
    Recipients(FilterAnswer),
}

const FORMS: [(Form, &str); 8] = [
    (
        Form::Mails(AddressTest::AnyWithAddress),
        "recipients with it, not an empty list",
    ),
    (
        Form::Mails(AddressTest::AllContain),
        "all addresses contain it",
    ),
    (
        Form::Mails(AddressTest::AllContainList),
        "all addresses contain the list of it",
    ),
    (Form::Mails(AddressTest::AllEqual), "all addresses = it"),
    (
        Form::Mails(AddressTest::AllEqualList),
        "all addresses = the list of it",
    ),
    (
        Form::Mails(AddressTest::FirstEquals),
        "the first address = it",
    ),
    (
        Form::Recipients(FilterAnswer::Object),
        "every recipient with it, as an object",
    ),
    (
        Form::Recipients(FilterAnswer::Address),
        "every recipient with it, its address",
    ),
];

/// One question for the mails with a recipient.
#[derive(Clone, Copy)]
struct ByRecipient<'a> {
    form: Form,
    field: Field,
    address: &'a str,
    after: Option<i64>,
    /// Filter by date first and by recipient in what is left, instead of
    /// joining both in one condition.
    in_turn: bool,
}

impl<'a> ByRecipient<'a> {
    fn filter(self) -> (Filter<'a>, FilterAnswer) {
        let field = match self.field {
            Field::To => RecipientField::To,
            Field::Cc => RecipientField::Cc,
            Field::Any => RecipientField::Any,
        };
        match self.form {
            Form::Mails(how) => {
                let recipient = MailTest::Recipient(field, how, self.address);
                let filter = match self.after.map(MailTest::ReceivedAfter) {
                    None => Filter::Mails(recipient),
                    Some(date) if self.in_turn => Filter::Chained(date, recipient),
                    Some(date) => Filter::Both(date, recipient),
                };
                (filter, FilterAnswer::Id)
            }
            Form::Recipients(answer) => {
                let filter = Filter::Recipients(field, self.address, self.after);
                (filter, answer)
            }
        }
    }

    fn wanted(self) -> Wanted<'a> {
        Wanted {
            received_after: self.after,
            message_id: None,
            address: Some((self.field, self.address)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Answered,
    /// Mail gave an error, or an answer that can't be read.
    Refused,
    Late,
    LeftOut,
}

/// The runs of one question.
struct Runs {
    state: State,
    times: Vec<Duration>,
    bytes: usize,
    replies: Vec<Reply>,
    note: String,
}

/// What one line of the report says.
struct Row {
    state: State,
    median: Duration,
    /// How many mails or recipients were named.
    number: Option<usize>,
    /// Whether the answer says which mails these are.
    names_mails: bool,
    faults: usize,
}

impl Row {
    fn usable(&self) -> bool {
        self.state == State::Answered && self.names_mails
    }
}

/// A filter that answered, to be counted next.
struct ToCount<'a> {
    name: String,
    filter: Filter<'a>,
    number: Option<usize>,
}

struct Filters<'p> {
    probe: &'p mut Probe,
    started: Instant,
    /// What Mail says about the newest mails, and then about some others.
    known: Vec<Mail>,
    /// The ways to count that Mail hasn't refused.
    counting: Vec<FilterAnswer>,
    /// Mail didn't answer again in time after the last deadline.
    blocked: bool,
    /// The questions that are asked however long the step has taken.
    last_part: bool,
}

impl Probe {
    pub fn measure_filters(&mut self) -> Outcome<()> {
        let started = Instant::now();
        let count = self.inbox_count()?;
        // So that the mail in the middle isn't one of the newest.
        if count < 3 * KNOWN {
            return failed(format!("the inbox needs at least {} mails", 3 * KNOWN));
        }
        self.line(format!(
            "\nMail's own filters, inbox with {count} mails\n\
             \x20 The mails that an answer names are compared with the date, the Message-ID and the\n\
             \x20 recipients that Mail gives for each mail by its id: all of the newest {KNOWN}, and up\n\
             \x20 to {OTHERS} of the others that it names. \"right\" means all of these and no other."
        ))?;
        let newest = self.newest_position(count)?;
        let mut filters = Filters {
            probe: self,
            started,
            known: Vec::new(),
            counting: vec![FilterAnswer::Count, FilterAnswer::CountItems],
            blocked: false,
            last_part: false,
        };
        filters.read_known(count, newest)?;
        filters.probe.line(stats::header())?;
        filters.by_date()?;
        filters.by_message_id()?;
        filters.by_recipient()?;
        filters.last_part = true;
        filters.every_mail(count)
    }
}

impl Filters<'_> {
    // -- what the answers are compared with

    fn read_mail(&self, id: i32) -> Result<Mail, String> {
        let questions = [
            MailField::MessageId,
            MailField::Received,
            MailField::To,
            MailField::Cc,
        ]
        .map(|field| Question::Inbox(Mails::Id(id), field));
        let values = self.probe.run_once(&questions, DEADLINE).result;
        let values = values.map_err(|error| format!("a mail could not be read: {error:?}"))?;
        let mail = match &values[..] {
            [message, Value::Date(received), to, cc] => (|| {
                Some(Mail {
                    id,
                    message_id: decode::text(message)?,
                    received: *received,
                    to: decode::addresses(to)?,
                    cc: decode::addresses(cc)?,
                })
            })(),
            _ => None,
        };
        mail.ok_or_else(|| "Mail's answers about one mail are not usable".into())
    }

    fn read_known(&mut self, count: usize, newest: End) -> Outcome<()> {
        let mails = newest_range(count, newest, KNOWN)?;
        let ids = self.probe.get(Question::Inbox(mails, MailField::Id))?;
        let mut ids = decode::mail_ids(&ids, KNOWN).map_err(Stop::Failed)?;
        let oldest = match newest {
            End::First => count,
            End::Last => 1,
        };
        for position in [count / 2, oldest] {
            let Ok(position) = i32::try_from(position) else {
                return failed("the inbox is too large to address");
            };
            let mail = Question::Inbox(Mails::Position(position), MailField::Id);
            let id = decode::int(&self.probe.get(mail)?).and_then(|id| i32::try_from(id).ok());
            let Some(id) = id else {
                return failed("a mail's id is not a number");
            };
            ids.push(id);
        }
        for id in ids {
            if self.started.elapsed() > LONGEST_READING {
                return failed("Mail is too slow to read the mails to compare with");
            }
            let mail = self.read_mail(id).map_err(Stop::Failed)?;
            self.known.push(mail);
        }
        self.known[..KNOWN].sort_by_key(|mail| std::cmp::Reverse(mail.received));
        Ok(())
    }

    /// A date after which `matches` of the newest mails that `fit` came in.
    fn date(&self, matches: usize, fit: impl Fn(&Mail) -> bool) -> Outcome<i64> {
        let newest = self.known.iter().take(KNOWN).filter(|mail| fit(mail));
        match date_for(newest.map(|mail| mail.received), matches) {
            Some(date) => Ok(date),
            None => failed(format!("no mail among the newest {KNOWN} fits a question")),
        }
    }

    /// Read some mails that an answer names and that aren't known yet, spread
    /// over the whole answer. A mail that can't be read stays unknown.
    fn learn(&mut self, ids: &[i32]) {
        let started = Instant::now();
        let unknown: Vec<_> = ids
            .iter()
            .filter(|id| !self.known.iter().any(|mail| mail.id == **id))
            .copied()
            .collect();
        let step = unknown.len().div_ceil(OTHERS).max(1);
        for id in unknown.into_iter().step_by(step) {
            if started.elapsed() > LONGEST_CHECK {
                break;
            }
            match self.read_mail(id) {
                Ok(mail) => self.known.push(mail),
                Err(_) => break,
            }
        }
    }

    // -- one question

    /// Wait until Mail answers, and say how long that took.
    fn recovered(&mut self) -> Outcome<bool> {
        let started = Instant::now();
        loop {
            let left = RECOVERY.saturating_sub(started.elapsed());
            if left < Duration::from_secs(1) {
                self.probe.line(format!(
                    "    after that deadline Mail still answered nothing for {} s",
                    RECOVERY.as_secs()
                ))?;
                return Ok(false);
            }
            match self.probe.process.ask(Question::AppName, left).result {
                Ok(_) => {
                    let seconds = started.elapsed().as_secs_f64();
                    self.probe.line(format!(
                        "    after that deadline Mail answered nothing for another {seconds:.1} s"
                    ))?;
                    return Ok(true);
                }
                Err(error) => still_there(error)?,
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    fn ask(&mut self, question: Question<'_>, runs: usize) -> Outcome<Runs> {
        let mut result = Runs {
            state: State::Answered,
            times: Vec::new(),
            bytes: 0,
            replies: Vec::new(),
            note: String::new(),
        };
        if !self.last_part && self.started.elapsed() > LONGEST {
            result.state = State::LeftOut;
            result.note = format!(
                "left out, because the step has taken more than {} minutes",
                LONGEST.as_secs() / 60
            );
            return Ok(result);
        }
        // Mail works off events in turn, so a question that is asked while it
        // still works on an old one would measure that one.
        if self.blocked {
            if !self.recovered()? {
                return failed("Mail stopped answering, so nothing more could be measured");
            }
            self.blocked = false;
        }
        for _ in 0..runs {
            let answer = self.probe.process.ask(question, DEADLINE);
            result.times.push(answer.elapsed);
            match answer.result {
                Ok(raw) => {
                    result.bytes = result.bytes.max(answer.reply_bytes);
                    result.replies.push(copy(raw));
                }
                Err(error) if late(error) => {
                    result.state = State::Late;
                    result.note = format!("hit the deadline of {} s", DEADLINE.as_secs());
                    break;
                }
                // Mail refuses the same event again, so once is enough.
                Err(error) => {
                    still_there(error)?;
                    result.state = State::Refused;
                    result.note = match error {
                        MailError::Reply(code) | MailError::Transport(code) => {
                            format!("REFUSED ({code})")
                        }
                        MailError::ObjectGone => "REFUSED (-1728, no such object)".into(),
                        other => format!("REFUSED ({other:?})"),
                    };
                    break;
                }
            }
            if answer.elapsed > LONG_RUN {
                break;
            }
        }
        Ok(result)
    }

    /// Write the line of a question, and after a deadline wait for Mail.
    fn write(&mut self, name: &str, runs: &Runs) -> Outcome<()> {
        if runs.state == State::LeftOut {
            return self.probe.line(format!("{name:<58} {}", runs.note));
        }
        self.probe
            .line(stats::row(name, &runs.times, runs.bytes, &runs.note))?;
        if runs.state == State::Late {
            self.blocked = !self.recovered()?;
        }
        Ok(())
    }

    fn filter(
        &mut self,
        name: &str,
        (filter, answer): (Filter<'_>, FilterAnswer),
        wanted: &Wanted<'_>,
        expected: Option<usize>,
    ) -> Outcome<Row> {
        let content = match answer {
            FilterAnswer::Id => Content::Ids,
            FilterAnswer::Address => Content::Addresses,
            FilterAnswer::Object => Content::Objects,
            FilterAnswer::Count | FilterAnswer::CountItems => Content::Count,
        };
        let mut runs = self.ask(Question::Filtered(filter, answer), RUNS)?;
        let mut row = Row {
            state: runs.state,
            median: Duration::MAX,
            number: None,
            names_mails: false,
            faults: 0,
        };
        if runs.state == State::Answered {
            let answers: Result<Vec<_>, _> = runs
                .replies
                .iter()
                .map(|reply| named(content, reply))
                .collect();
            match answers {
                Ok(answers) => {
                    let first = &answers[0];
                    let Verdict { faults, mut note } = match first {
                        Named::Mails(ids) => {
                            self.learn(ids);
                            judge(ids, wanted, &self.known)
                        }
                        Named::Number(number) => judge_number(*number, expected),
                    };
                    if answers.iter().any(|answer| answer != first) {
                        note += ", OTHER RUNS NAMED OTHERS";
                    }
                    runs.note = note;
                    row.faults = faults;
                    row.number = Some(first.number());
                    row.names_mails = matches!(first, Named::Mails(_));
                    if let Some(summary) = stats::summarize(&runs.times) {
                        row.median = summary.median;
                    }
                }
                Err(problem) => {
                    runs.note = format!("NOT USABLE: {problem}");
                    row.state = State::Refused;
                }
            }
        }
        self.write(name, &runs)?;
        Ok(row)
    }

    /// Say that the larger questions are left out if this one was too slow.
    fn too_slow(&mut self, row: &Row) -> Outcome<bool> {
        match row.state {
            State::Late => {
                self.probe
                    .line("    larger questions of this kind are left out")?;
                Ok(true)
            }
            State::LeftOut => Ok(true),
            State::Answered | State::Refused => Ok(false),
        }
    }

    /// Count what each filter names. The way of counting that Mail accepts
    /// first is kept, because it doesn't depend on the filter.
    fn count(&mut self, filters: Vec<ToCount<'_>>) -> Outcome<()> {
        for ToCount {
            name,
            filter,
            number,
        } in filters
        {
            for way in self.counting.clone() {
                let each = match way {
                    FilterAnswer::CountItems => "count each item",
                    _ => "count",
                };
                let question = (filter, way);
                let row = self.filter(
                    &format!("{name}: {each}"),
                    question,
                    &Wanted::default(),
                    number,
                )?;
                if self.too_slow(&row)? {
                    return Ok(());
                }
                if row.state == State::Answered {
                    self.counting = vec![way];
                    break;
                }
            }
        }
        Ok(())
    }

    // -- the parts of the step

    fn by_date(&mut self) -> Outcome<()> {
        self.probe.line(
            "1. Received after a date that leaves 0, 1, 20 and 100 mails: does it cost per mail \
             that is named, or per mail in the inbox?",
        )?;
        let mut to_count = Vec::new();
        for matches in [0, 1, 20, 100] {
            let date = self.date(matches, |_| true)?;
            let filter = Filter::Mails(MailTest::ReceivedAfter(date));
            let wanted = Wanted {
                received_after: Some(date),
                ..Wanted::default()
            };
            let name = format!("after a date, for {matches}");
            let row = self.filter(
                &format!("{name}: ids"),
                (filter, FilterAnswer::Id),
                &wanted,
                None,
            )?;
            if self.too_slow(&row)? {
                break;
            }
            to_count.push(ToCount {
                name,
                filter,
                number: row.number,
            });
        }
        self.count(to_count)
    }

    fn by_message_id(&mut self) -> Outcome<()> {
        self.probe
            .line("2. One Message-ID: does it matter where in the inbox the mail is?")?;
        let of = |index: usize| self.known[index].message_id.clone();
        let mails = [
            ("the newest mail", of(0)),
            ("the mail in the middle", of(KNOWN)),
            ("the oldest mail", of(KNOWN + 1)),
            ("no mail", NO_MESSAGE.into()),
        ];
        let mut to_count = Vec::new();
        for (what, message) in &mails {
            let filter = Filter::Mails(MailTest::MessageId(message));
            let wanted = Wanted {
                message_id: Some(message),
                ..Wanted::default()
            };
            let name = format!("Message-ID of {what}");
            let row = self.filter(
                &format!("{name}: id"),
                (filter, FilterAnswer::Id),
                &wanted,
                None,
            )?;
            if self.too_slow(&row)? {
                break;
            }
            to_count.push(ToCount {
                name,
                filter,
                number: row.number,
            });
        }
        self.count(to_count)
    }

    fn recipient(&mut self, name: &str, question: ByRecipient<'_>) -> Outcome<Row> {
        let wanted = question.wanted();
        // Only complete when a date leaves nothing but the newest mails.
        let expected = question
            .after
            .map(|_| self.known.iter().filter(|mail| wanted.fits(mail)).count());
        self.filter(name, question.filter(), &wanted, expected)
    }

    fn by_recipient(&mut self) -> Outcome<()> {
        self.probe.line(
            "3. Filters by recipient. First every form for the account's address in To, with a \
             date that leaves 20 mails: which does Mail accept, and are the mails right?",
        )?;
        let after = self.date(20, |mail| mail.has(Field::To, ADDRESS))?;
        let mut tried = Vec::new();
        for (form, label) in FORMS {
            let question = ByRecipient {
                form,
                field: Field::To,
                address: ADDRESS,
                after: Some(after),
                in_turn: false,
            };
            let row = self.recipient(&format!("To, date: {label}"), question)?;
            tried.push((form, label, row));
        }
        let best = tried
            .iter()
            .filter(|(.., row)| row.usable() && row.number != Some(0))
            .min_by_key(|(.., row)| (row.faults, row.median))
            .map(|(form, label, row)| (*form, *label, row.faults));
        let Some((form, label, fewest)) = best else {
            self.probe
                .line("    no form named mails by recipient together with a date")?;
            // A form that was refused together with a date may work alone.
            tried.retain(|(.., row)| row.state == State::Refused);
            return self.whole_inbox(tried.iter().map(|(form, label, _)| (*form, *label)));
        };
        self.probe.line(format!(
            "    the best form is \"{label}\", with {fewest} mails missing or wrong"
        ))?;

        self.probe.line(
            "4. The best form together with a date, for 0, 1 and 20 mails: joined in one \
             condition, and as two filters in turn",
        )?;
        self.with_date("To, date AND", form, Field::To, false)?;
        self.with_date("Cc, date AND", form, Field::Cc, false)?;
        self.with_date("any field, date AND", form, Field::Any, false)?;
        match form {
            Form::Mails(_) => self.with_date("To, first date, then", form, Field::To, true)?,
            Form::Recipients(_) => self
                .probe
                .line("    this form always filters by date first and then by recipient")?,
        }

        tried.retain(|(.., row)| row.usable() && row.faults == fewest);
        tried.sort_by_key(|(.., row)| row.median);
        self.whole_inbox(tried.iter().map(|(form, label, _)| (*form, *label)))
    }

    /// One form together with a date that leaves 0, 1 and 20 mails.
    fn with_date(&mut self, what: &str, form: Form, field: Field, in_turn: bool) -> Outcome<()> {
        let mut to_count = Vec::new();
        for (matches, address, leaves) in [(0, NOBODY, 20), (1, ADDRESS, 1), (20, ADDRESS, 20)] {
            let after = self.date(leaves, |mail| mail.has(field, ADDRESS))?;
            let question = ByRecipient {
                form,
                field,
                address,
                after: Some(after),
                in_turn,
            };
            let name = format!("{what} recipient, for {matches}");
            let row = self.recipient(&format!("{name}: ids"), question)?;
            if self.too_slow(&row)? {
                break;
            }
            to_count.push(ToCount {
                name,
                filter: question.filter().0,
                number: row.number,
            });
        }
        self.count(to_count)
    }

    /// Filters by recipient alone, which have to look at every mail.
    fn whole_inbox(&mut self, forms: impl Iterator<Item = (Form, &'static str)>) -> Outcome<()> {
        self.probe.line(
            "3, continued. The forms with the fewest errors without a date, so over the whole \
             inbox. No address has exactly 1 or 20 of the generated mails: one has none, and the \
             rarest is in the Cc of about 4 in 100 mails and in the To of about 8",
        )?;
        let mut best: Option<(Form, Row)> = None;
        for (form, label) in forms {
            let question = ByRecipient {
                form,
                field: Field::To,
                address: NOBODY,
                after: None,
                in_turn: false,
            };
            let row = self.recipient(&format!("To, no mail: {label}"), question)?;
            let faster =
                |(_, best): &(Form, Row)| (row.faults, row.median) < (best.faults, best.median);
            if row.usable() && best.as_ref().is_none_or(faster) {
                best = Some((form, row));
            }
        }
        let Some((form, first)) = best else {
            return self.probe.line(
                "    no form answered for the whole inbox, so there is nothing larger to ask",
            );
        };
        let alone = |field, address| ByRecipient {
            form,
            field,
            address,
            after: None,
            in_turn: false,
        };
        let mut to_count = vec![ToCount {
            name: "To, no mail".into(),
            filter: alone(Field::To, NOBODY).filter().0,
            number: first.number,
        }];
        for (name, field, address) in [
            ("Cc, no mail", Field::Cc, NOBODY),
            ("any field, no mail", Field::Any, NOBODY),
            ("Cc, the rarest address", Field::Cc, RARE),
            ("To, the rarest address", Field::To, RARE),
        ] {
            let question = alone(field, address);
            let row = self.recipient(&format!("{name}: ids"), question)?;
            if self.too_slow(&row)? {
                break;
            }
            to_count.push(ToCount {
                name: name.into(),
                filter: question.filter().0,
                number: row.number,
            });
        }
        self.count(to_count)
    }

    fn every_mail(&mut self, count: usize) -> Outcome<()> {
        self.probe
            .line("6. All mails in one event, once each (the counts of 5 follow each filter)")?;
        for (field, what) in [
            (MailField::Id, "ids"),
            (MailField::Received, "dates"),
            (MailField::To, "To addresses"),
        ] {
            let mut runs = self.ask(Question::Inbox(Mails::Every, field), 1)?;
            if let [reply] = &runs.replies[..] {
                let value = reply.value();
                let number = match &value {
                    Value::List(items) => items.len(),
                    _ => 0,
                };
                let note = range_answer(field, &value, count);
                let note = note.err().unwrap_or_else(|| "right".into());
                runs.note = format!("named {number}, {note}");
            }
            self.write(&format!("every mail at once: {what}"), &runs)?;
        }
        Ok(())
    }
}

/// End the step when Mail itself is gone. Any other error is a result.
fn still_there(error: MailError) -> Outcome<()> {
    match error {
        MailError::NotRunning | MailError::IdentityChanged => {
            failed("Mail ended or was started again during the measurement")
        }
        _ => Ok(()),
    }
}
