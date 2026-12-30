//! `messages.reply` for an attended program on a test Mac: the same code from
//! the start of the command on, with the real reader and the real Mail.
//!
//! Three things of a call are made up. The Fonso's session and its permission
//! exist only in this process. No daemon names the computer. And no person sees
//! the card: whoever makes the call decides it here. So only a program that has
//! made sure that all mail on the computer is made up may use this.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use cerebellum_ability::package::{parse_builtin, HOST_BUILTINS, MAIL_ADDRESS};
use serde_json::{json, Value};
use subc_protocol::{
    scope::{ScopeAttributes, ScopeKind, ScopeStamp},
    BindIdentity, Frame, FrameType, Principal, RouteTarget,
};
use tokio::{sync::mpsc, time::Instant};

use crate::{
    ability_grants::{turn_on::AbilityVersion, AbilityGrants, GrantRow, InvocationGuard, Picks},
    ability_runtime::Failure,
    ability_use::{
        host_command::{self, Context, Outcome},
        Audit, Call, Ingress,
    },
    budgets::BROWSER_ENVELOPE_MS,
    cingulate_client::{
        desk::ConsentDesk,
        features::CingulateFeatures,
        live_call::LiveCall,
        route::{BoxFuture, CallError, CingulateOpener, CingulateRoute},
        wire,
    },
    email_rules,
    mail_address::{desk::MailOfAddress, MailWorker},
    AcceptedBindFacts, HealthState, JournalPersistence, Planes,
};

use super::super::ReplyRequest;

const AGENT: &str = "desk-probe";
const CHANNEL: u16 = 1;
const EPOCH: u32 = 1;
const CARD: &str = "desk-probe-card";

/// Decides about the card, which it gets as Approvals would. True approves it.
/// It may take its time and may ask Mail something.
pub type AtCard = Box<dyn FnOnce(&Value) -> bool + Send>;

fn locked<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|error| error.into_inner())
}

/// Stands in for Approvals and for the person. One card at a time.
#[derive(Default)]
struct Decider {
    at_card: Mutex<Option<AtCard>>,
    card: Mutex<Option<Value>>,
}

struct ToDecider(Arc<Decider>);

impl CingulateOpener for ToDecider {
    fn open<'a>(
        &'a self,
        _: &'a LiveCall,
    ) -> BoxFuture<'a, Result<Box<dyn CingulateRoute>, CallError>> {
        let route: Box<dyn CingulateRoute> = Box::new(ToDecider(Arc::clone(&self.0)));
        Box::pin(async { Ok(route) })
    }
}

impl CingulateRoute for ToDecider {
    fn features(&self) -> Option<CingulateFeatures> {
        Some(CingulateFeatures {
            transient_preview_once: true,
            ..Default::default()
        })
    }

    fn call<'a>(
        &'a mut self,
        method: &'a str,
        params: Value,
    ) -> BoxFuture<'a, Result<Value, CallError>> {
        Box::pin(async move {
            match method {
                wire::CONSENT_REQUEST => {
                    *locked(&self.0.card) = Some(params);
                    Ok(json!({"elicitation_id": CARD}))
                }
                wire::CONSENT_AWAIT => self.decide().await,
                _ => Ok(json!({})),
            }
        })
    }
}

impl ToDecider {
    async fn decide(&self) -> Result<Value, CallError> {
        let failed = CallError::Transport { code: None };
        let card = locked(&self.0.card).clone();
        let at_card = locked(&self.0.at_card).take();
        let (Some(card), Some(at_card)) = (card, at_card) else {
            return Err(failed);
        };
        let requester = card["requester_ref"].clone();
        let Ok(approve) = tokio::task::spawn_blocking(move || at_card(&card)).await else {
            return Err(failed);
        };
        Ok(json!({
            "elicitation_id": CARD, "state": "answered", "requester_ref": requester,
            "answered_choice_id": if approve { "approve" } else { "deny" },
        }))
    }
}

/// What came of one reply.
pub struct Answered {
    /// What the Fonso would get.
    pub reply: Value,
    /// The card, or None if none was shown.
    pub card: Option<Value>,
    #[cfg_attr(test, allow(dead_code, reason = "only the attended program prints it"))]
    pub took: Duration,
}

/// Replies to the mail for one address, one after the other in one process.
pub struct Replies {
    planes: Planes,
    runtime: tokio::runtime::Runtime,
    decider: Arc<Decider>,
    worker: Arc<MailWorker>,
    address: String,
    /// Where the note of the answered emails lies.
    notes: PathBuf,
}

impl Replies {
    /// The notes lie in the data home, which the caller has checked to be a
    /// private folder of this run.
    #[cfg(not(test))]
    pub fn in_apple_mail(mail: &MailOfAddress) -> Result<Self, String> {
        let notes = cerebellum_core::journal::journal_data_path(crate::mail_replies::FILE)
            .map_err(|error| format!("{error:?}"))?;
        let computer = email_rules::ComputerId::from_connected_devices_self("1".repeat(32))
            .ok_or("no made-up computer")?;
        let replies = Self::new(mail, email_rules::Store::production(), notes)?;
        let management = &replies.planes.management;
        let reader = email_rules::ComputerReader::made_up(computer);
        let _ = management.abilities.email_computer.set(reader);
        {
            // As the module does at its start.
            let _entered = replies.runtime.enter();
            super::super::remove_leftovers_at_start(&management.abilities.email_rules.leftovers);
        }
        Ok(replies)
    }

    fn new(
        mail: &MailOfAddress,
        rules: email_rules::Store,
        notes: PathBuf,
    ) -> Result<Self, String> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|error| error.to_string())?;
        let entered = runtime.enter();
        let health = Arc::new(HealthState::new());
        let mut planes = Planes::with_browser_config_journaling(
            health,
            None,
            // The journal and every other store of the module stay in memory.
            JournalPersistence::Isolated,
        );
        let management = Arc::get_mut(&mut planes.management).ok_or("the planes are shared")?;
        management.abilities.email_rules = rules;
        let grants = AbilityGrants::in_memory();
        #[cfg(any(test, feature = "test-support"))]
        grants.enable_unrestricted_mail_fixture(AGENT);
        management.abilities.ability_grants = Some(Arc::new(grants));
        let decider = Arc::<Decider>::default();
        let opener = ToDecider(Arc::clone(&decider));
        planes.consent = Arc::new(ConsentDesk::new(Arc::new(opener)));
        planes.routes.insert(CHANNEL, EPOCH, session());
        drop(entered);
        Ok(Self {
            planes,
            runtime,
            decider,
            worker: mail.worker(),
            address: mail.address().to_owned(),
            notes,
        })
    }

    /// The permission to read and answer the mail for the address.
    fn guard(&self, deadline: Instant) -> Result<Arc<InvocationGuard>, String> {
        let builtin = HOST_BUILTINS
            .iter()
            .find(|builtin| builtin.name == MAIL_ADDRESS)
            .ok_or("this build has no such ability")?;
        let package = parse_builtin(builtin.manifest).map_err(|error| format!("{error:?}"))?;
        let version = AbilityVersion::from_package(&package);
        let grants = self.planes.management.abilities.ability_grants.as_ref();
        let grants = grants.ok_or("there are no permissions")?;
        let snapshot = || {
            let snapshot = grants.snapshot(AGENT, MAIL_ADDRESS);
            snapshot.map_err(|error| error.code().to_owned())
        };
        let mut saved = snapshot()?;
        if saved.row.is_none() {
            let row = GrantRow {
                agent_id: AGENT.into(),
                ability: version.ability.clone(),
                reach: version.reach.clone(),
                reach_digest: version.reach_digest.clone(),
                acts_allowed: version.acts,
                picks: Picks {
                    apps: vec![],
                    sites: vec![],
                    stores: Default::default(),
                    mail_address: Some(self.address.clone()),
                },
                granted_at_ms: 1,
                machine_uuid: None,
            };
            grants
                .compare_and_write(row, saved.stamp)
                .map_err(|error| error.code().to_owned())?;
            saved = snapshot()?;
        }
        let row = saved.row.ok_or("the permission was not saved")?;
        InvocationGuard::bind(grants, &row, saved.stamp, version, Some(deadline), None)
            .map_err(|error| error.code().to_owned())
    }

    /// Answer the mail with this id. `run` sends, as the product does it with
    /// its own adapter.
    fn answer_with<F>(
        &self,
        id: &str,
        text: &str,
        at_card: AtCard,
        run: impl FnOnce(Context, ReplyRequest) -> F + Send + 'static,
    ) -> Result<Answered, String>
    where
        F: std::future::Future<Output = Outcome> + Send,
    {
        *locked(&self.decider.card) = None;
        *locked(&self.decider.at_card) = Some(at_card);
        let started = Instant::now();
        let deadline = started + Duration::from_millis(BROWSER_ENVELOPE_MS);
        let guard = self.guard(deadline)?;
        let request = ReplyRequest {
            worker: Arc::clone(&self.worker),
            replies: Arc::clone(&self.planes.management.abilities.email_rules.replies),
            address: self.address.clone(),
            id: id.to_owned(),
            text: text.to_owned(),
        };
        let flags = crate::control_flags();
        let frame = Frame::build(FrameType::Request, flags, CHANNEL, EPOCH, 1, Vec::new())
            .map_err(|error| error.to_string())?;
        let facts = self.planes.routes.get(CHANNEL, EPOCH);
        let facts = facts.ok_or("the session is gone")?;
        let (writer, _replies) = mpsc::channel(1);
        let services = self.planes.ability_services(&frame, &facts, &writer);
        let call = Call {
            frame: &frame,
            facts: &facts,
            planes: &services,
            gate: crate::terminal_arbiter::ability_call::unowned_ability_call(frame.clone()),
            arbitrated: true,
            ingress: Ingress {
                key: Some("desk-probe-key"),
                ..Ingress::default()
            },
            started,
            deadline: Some(deadline),
            cancel: None,
        };
        let mut audit = Audit::default();
        audit.command_activity = Some(host_command::HandlerActivity::new(
            audit.call_log(&call),
            Arc::clone(&call.gate),
        ));
        let counted = Arc::new(self.planes.health.enter_request());
        let run = move |context| run(context, request);
        let command = host_command::start(&call, true, &guard, &mut audit, run);
        let command = crate::call_context::ROUTE_GUARD.scope(counted, command);
        let reply = match self.runtime.block_on(Box::pin(command)) {
            Ok(reply) | Err(Failure::Reply(reply)) => reply,
            Err(Failure::CommitInProgress | Failure::Stopped) => json!({"outcome": "stopped"}),
        };
        Ok(Answered {
            reply,
            card: locked(&self.decider.card).take(),
            took: started.elapsed(),
        })
    }

    /// How many answered emails the note on disk names.
    pub fn noted(&self) -> Result<usize, String> {
        let bytes = match std::fs::read(&self.notes) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            bytes => bytes.map_err(|error| error.to_string())?,
        };
        let notes: Value = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        let replies = notes["replies"].as_array();
        replies.map(Vec::len).ok_or("it lists no replies".into())
    }
}

/// The session of a Fonso, as the daemon binds one.
fn session() -> AcceptedBindFacts {
    let owner = Principal::Reserved {
        module_id: "prefrontal".into(),
    };
    let attributes = ScopeAttributes::new()
        .with_delegates(true)
        .with_agent_id(Some(AGENT.into()));
    let stamp = ScopeStamp::new(owner.clone(), "desk-probe-head", 1, ScopeKind::Head)
        .with_owner_authorized(true)
        .with_attributes(attributes);
    AcceptedBindFacts::from_bind(
        &BindIdentity::new("desk-probe", "session"),
        Some(owner),
        None,
        None,
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
    .with_scope(Some(stamp))
}

#[cfg(not(test))]
mod in_mail {
    use super::super::message::{BeforeSend, Logged, Seen};
    use super::*;
    use crate::ability_use::host_command::mail::{connect_restarts, native::Native, removal, send};

    /// What the reply did in Mail.
    pub struct InMail {
        /// A line for each event, without any text or address.
        pub events: Vec<String>,
        /// How long Mail needed for all of them. A reply gives it 42 seconds.
        pub time: Duration,
        /// How many files Mail counted in the reply when it was read back last.
        pub files: Option<u32>,
    }

    impl Replies {
        /// `before_send` gets the number of the outgoing message when only the
        /// sending is left, and an error keeps it from being sent.
        pub fn answer(
            &self,
            id: &str,
            text: &str,
            at_card: AtCard,
            before_send: BeforeSend,
        ) -> Result<(Answered, InMail), String> {
            let seen = Arc::<Mutex<Seen>>::default();
            let mail = Logged::watched(Arc::clone(&seen), before_send);
            let run =
                move |context: Context, request: ReplyRequest| send::run(context, request, mail);
            let answered = self.answer_with(id, text, at_card, run)?;
            let mut seen = locked(&seen);
            let in_mail = InMail {
                events: std::mem::take(&mut seen.events),
                time: seen.time,
                files: seen.files,
            };
            Ok((answered, in_mail))
        }

        /// From now on a reply may restart Mail, as in the module, except that
        /// nobody has to have used the computer only for `nobody_there`. The
        /// module's five minutes stay where this isn't called.
        pub fn may_restart_mail(&self, nobody_there: Duration) {
            let restarts = &self.planes.management.abilities.email_rules.restarts;
            restarts.shorten_for_attended_check(nobody_there);
            connect_restarts(restarts, &self.planes.activity);
        }

        /// Why Mail wouldn't be restarted at this moment.
        pub fn why_no_restart(&self) -> Option<String> {
            let restarts = &self.planes.management.abilities.email_rules.restarts;
            restarts.possible().err().map(|unmet| format!("{unmet:?}"))
        }

        pub fn restarts(&self) -> Result<Vec<Value>, String> {
            let mut rows = Vec::new();
            for line in self.planes.activity_lines_for_test().lines() {
                let row: Value = serde_json::from_str(line).map_err(|error| error.to_string())?;
                if row["what"] == "mail_restart" {
                    rows.push(row);
                }
            }
            Ok(rows)
        }

        /// The activity log doesn't keep restart durations. Compare the saved
        /// request time with the new Mail process's start time instead.
        pub fn away_ms(&self, started_us: u64) -> Result<Option<u64>, String> {
            let restarts = &self.planes.management.abilities.email_rules.restarts;
            Ok(restarts
                .requested_ms_for_probe()
                .map_err(|error| error.to_string())?
                .and_then(|asked| (started_us / 1_000).checked_sub(asked)))
        }

        /// Remove what the replies left in Mail's list of signatures. The module
        /// does it some time after a call, which this process doesn't live to
        /// see.
        pub fn remove_left_signatures(&self) {
            let leftovers = &self.planes.management.abilities.email_rules.leftovers;
            let _ = removal::remove_leftovers(&mut Native::which_may_ask(true), leftovers, None);
        }
    }
}
#[cfg(not(test))]
pub use in_mail::InMail;

#[cfg(test)]
mod tests;
