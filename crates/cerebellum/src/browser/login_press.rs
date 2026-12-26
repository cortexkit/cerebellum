//! One approval for a sign-in: the person who lets a Fonso sign in with a saved
//! login isn't asked a second time about pressing the button of the form that the
//! login was filled into.
//!
//! A fill that ends well leaves a [`LoginPress`] in the tab. It allows one press
//! of that form's only submit button, on that same page, if nothing else was put
//! into the form before or after and the page didn't change the form. What goes
//! into the rest of the page, such as closing a cookie notice, doesn't count.
//! Every other press asks as if it weren't there.
//!
//! It never stands above the ordinary authorization. `click` turns to it only
//! after the ordinary authorization has refused for a missing approval, so a
//! refusal for any other reason stands, and so does the person's no to the site
//! ([`DeclinedSites`]). It's kept in memory only.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Mutex, PoisonError};
use std::time::{Instant, SystemTime};

use super::fill::{FillTarget, LoginField};
use super::{BrowserCapability, BrowserPlane};
use crate::authorization::{self, Action, AuthorizationError, HazardClass, Severity};
use crate::classification::{
    credential_token, financial_token, AssociatedFormControl, FormMethod, FormPress,
    NonTypeClassificationRecord,
};
use crate::snapshot_store::{CommittedDocument, FrameDocument};
use crate::AcceptedBindFacts;
use cerebellum_core::identity::RouteIdentity;

/// The journal's word for a press that was allowed this way.
pub(crate) const SAVED_LOGIN: &str = "saved_login";

/// What the reply of the fill says while the press is allowed.
pub(crate) const COVERS_ONE_PRESS: &str =
    "The person's approval of this login also covers pressing this form's sign-in button once.";

tokio::task_local! {
    /// Whether the call at hand may use such a permission, see [`may_press`].
    /// The browser plane doesn't see the route, so the code that does sets it.
    static MAY_PRESS: bool;
}

/// Whether a Fonso makes this call in its own chat, itself or with a program that
/// it runs there.
pub(crate) fn in_own_chat(facts: &AcceptedBindFacts) -> bool {
    facts.flow_id.is_none()
        && !crate::codemode::legacy_run(facts)
        && crate::codemode::admitted_head_scope(facts.head_context()).is_some()
        && crate::grant_enforcement::current_invocation().is_none()
}

/// Whether a Fonso or one of its workers makes this call. An ability and an
/// automation act without the person looking on, so the approval of a login
/// covers no press of theirs. Whether it covers one of a worker's is for the
/// vault to say.
pub(crate) fn may_press(facts: &AcceptedBindFacts) -> bool {
    in_own_chat(facts)
        || (facts.flow_id.is_none()
            && !crate::codemode::legacy_run(facts)
            && crate::permission_scope::worker_parent(facts.head_context()).is_some()
            && crate::grant_enforcement::current_invocation().is_none())
}

pub(crate) async fn with_login_press<F: std::future::Future>(
    allowed: bool,
    future: F,
) -> F::Output {
    MAY_PRESS.scope(allowed, future).await
}

/// The form that a login was filled into.
pub(super) struct LoginForm {
    form: String,
    frame: Option<FrameDocument>,
    /// The username and the password field.
    filled: [String; 2],
    /// The form's fields for passwords, codes and payment details.
    marked: Vec<AssociatedFormControl>,
    /// How the form was sent when the login went in, if that was certain.
    press: Option<FormPress>,
    /// The one site that the vault released the login for.
    origin: String,
}

impl LoginForm {
    /// The form of these fields, if the whole login goes into one.
    pub(super) fn of(targets: &[FillTarget], origin: &str) -> Option<Self> {
        let field = |wanted| targets.iter().find(|target| target.field == wanted);
        let username = field(LoginField::Username)?;
        let password = field(LoginField::Password)?;
        if username.value.is_empty() || password.value.is_empty() {
            return None;
        }
        let form = password.classification.form_owner.clone()?;
        if targets
            .iter()
            .any(|target| target.classification.form_owner.as_ref() != Some(&form))
        {
            return None;
        }
        Some(Self {
            form,
            frame: password.frame.clone(),
            filled: [username, password].map(|field| field.classification.node_identity.clone()),
            marked: marked_controls(&password.classification),
            press: password.classification.form_press.clone(),
            origin: origin.to_owned(),
        })
    }

    fn is_sent_by(&self, record: &NonTypeClassificationRecord) -> bool {
        let login_only = BTreeSet::from([HazardClass::CredentialFormSubmit]);
        record.form_owner.as_ref() == Some(&self.form)
            && authorization::target_hazards(Action::Click, Some(record))
                .is_ok_and(|hazards| hazards == login_only)
            && record.activation_invokes_form_submit
            && self.press.as_ref().is_some_and(|press| {
                // A GET would put the password into the address.
                press.method == FormMethod::Post
                    && press.destination_origin == self.origin
                    && record
                        .form_press
                        .as_ref()
                        .is_some_and(|live| press.matches_after_fill(live))
            })
            && record
                .activation_destination_origin
                .as_ref()
                .is_none_or(|destination| *destination == self.origin)
            && self.filled.iter().all(|field| {
                record
                    .associated_form_controls
                    .iter()
                    .any(|control| control.node_identity == *field)
            })
            && marked_controls(record) == self.marked
    }
}

/// One input into a page: where it went.
#[derive(Debug, PartialEq, Eq, Hash)]
struct PageInput {
    frame: Option<String>,
    forms: Option<Vec<String>>,
}

impl PageInput {
    /// Whether it went into this form, or may have.
    fn reached(&self, form: &LoginForm) -> bool {
        let form_frame = form.frame.as_ref().map(|frame| &frame.frame_id);
        self.forms
            .as_ref()
            .is_none_or(|forms| forms.contains(&form.form))
            // Which form an embedded page stands in can't be told from inside it.
            || (self.frame.is_some()
                && self.frame.as_ref() != form_frame
                && form.press.as_ref().is_some_and(|press| press.holds_frame))
    }
}

/// The controls of a field's or button's form that take something secret. A page
/// may add a button of its own after the fill, but no such field.
fn marked_controls(record: &NonTypeClassificationRecord) -> Vec<AssociatedFormControl> {
    let mut marked: Vec<_> = record
        .associated_form_controls
        .iter()
        .filter(|control| {
            control.password
                || control
                    .autocomplete_tokens
                    .iter()
                    .any(|token| credential_token(token) || financial_token(token))
        })
        .cloned()
        .collect();
    marked.sort_by(|one, other| one.node_identity.cmp(&other.node_identity));
    marked
}

/// The permission for one press. Only a fill makes one, and taking it out of the
/// tab uses it up, whatever becomes of the press.
pub(super) struct LoginPress {
    agent: String,
    document: CommittedDocument,
    form: LoginForm,
    until: Instant,
    /// The same moment on the wall clock: the other one can stand still while
    /// the computer sleeps.
    until_wall: SystemTime,
}

impl std::fmt::Debug for LoginPress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginPress").finish_non_exhaustive()
    }
}

impl LoginPress {
    /// Whether the tab still shows the page that was filled, without having left
    /// it meanwhile. A page that comes back from the browser's history keeps its
    /// loader, but the history then lists other pages.
    pub(super) fn is_on(&self, live: &CommittedDocument) -> bool {
        self.document.loader_id == live.loader_id
            && self.document.security_origin == live.security_origin
            && self.document.entry_id == live.entry_id
            && self.document.current_index == live.current_index
            && self.document.history == live.history
    }

    fn in_time(&self) -> bool {
        Instant::now() < self.until && SystemTime::now() < self.until_wall
    }

    fn covers(&self, press: &Press<'_>) -> bool {
        let same_frame = match (&self.form.frame, press.frame) {
            (None, None) => true,
            (Some(filled), Some(pressed)) => filled.same_document(pressed),
            _ => false,
        };
        self.in_time()
            && same_frame
            && self.agent == press.agent
            && self.is_on(press.live)
            && press.read.loader_id == self.document.loader_id
            && self.form.is_sent_by(press.record)
            // The severity in the call can be higher than the press needs. The
            // login's approval covers sending a login and nothing above it.
            && Severity::new(authorization::MUTATE_DURABLE, true, false).covers(press.severity)
    }
}

/// A press that the ordinary authorization has no approval for.
struct Press<'a> {
    agent: &'a str,
    record: &'a NonTypeClassificationRecord,
    severity: Severity,
    /// The page that the button was read from, and the one shown now.
    read: &'a CommittedDocument,
    live: &'a CommittedDocument,
    frame: Option<&'a FrameDocument>,
}

/// What a tab knows about presses that a login allows.
#[derive(Debug, Default)]
pub(super) struct LoginPresses {
    open: Option<LoginPress>,
    /// What was typed, chosen or pressed in each page, by the page's loader.
    inputs: HashMap<String, HashSet<PageInput>>,
}

impl LoginPresses {
    /// Something else was put into this page.
    fn note_input(&mut self, page: Option<&CommittedDocument>, input: PageInput) {
        self.open
            .take_if(|open| page.is_none() || input.reached(&open.form));
        if let Some(page) = page {
            self.inputs
                .entry(page.loader_id.clone())
                .or_default()
                .insert(input);
        }
    }

    fn has_input(&self, press: &LoginPress) -> bool {
        self.inputs
            .get(&press.document.loader_id)
            .is_some_and(|inputs| inputs.iter().any(|input| input.reached(&press.form)))
    }

    pub(super) fn forget(&mut self) {
        self.open = None;
    }

    pub(super) fn follow_main_document(&mut self, live: &CommittedDocument) {
        self.open.take_if(|open| !open.is_on(live));
    }
}

impl BrowserPlane {
    /// Leave a permission for one press after a fill that ended well. Returns
    /// whether there is one.
    pub(super) async fn allow_login_press(
        &self,
        identity: &RouteIdentity,
        form: LoginForm,
        document: CommittedDocument,
    ) -> bool {
        let (now, wall) = (Instant::now(), SystemTime::now());
        let (Some(until), Some(until_wall)) = (
            now.checked_add(self.fill_window_cap),
            wall.checked_add(self.fill_window_cap),
        ) else {
            return false;
        };
        let press = LoginPress {
            agent: identity.agent_project_id.clone(),
            document,
            form,
            until,
            until_wall,
        };
        if self.person_declined(identity, &press).await {
            return false;
        }
        let mut state = self.state.lock().await;
        let Some(presses) = state
            .contexts
            .get_mut(&identity.conversation_key)
            .filter(|context| !context.ended)
            .map(|context| &mut context.login_presses)
        else {
            return false;
        };
        if presses.has_input(&press) {
            return false;
        }
        presses.open = Some(press);
        true
    }

    /// Take the permission out of the tab if it covers exactly this press. The
    /// caller has nothing to give back: if the press then fails, the next one asks.
    pub(super) async fn take_login_press(
        &self,
        identity: &RouteIdentity,
        refusal: &AuthorizationError,
        record: &NonTypeClassificationRecord,
        severity: Severity,
        read: &CommittedDocument,
        frame: Option<&FrameDocument>,
    ) -> Option<LoginPress> {
        if !refusal.is_missing_approval()
            || !MAY_PRESS.try_with(|allowed| *allowed).unwrap_or(false)
            || crate::grant_enforcement::current_invocation().is_some()
        {
            return None;
        }
        self.state
            .lock()
            .await
            .contexts
            .get(&identity.conversation_key)
            .filter(|context| context.login_presses.open.is_some())?;
        let (_, _, deadline_ms) = self.session_gate.as_ref()?;
        let operation = self
            .admit_operation(identity, BrowserCapability::Click)
            .ok()??;
        let (operation, live) = self
            .read_live_document(identity, operation, *deadline_ms)
            .await
            .ok()?;
        operation.finish();
        let press = Press {
            agent: &identity.agent_project_id,
            record,
            severity,
            read,
            live: &live,
            frame,
        };
        let taken = self
            .state
            .lock()
            .await
            .contexts
            .get_mut(&identity.conversation_key)
            .filter(|context| !context.ended)?
            .login_presses
            .open
            .take_if(|open| open.covers(&press))?;
        if self.person_declined(identity, &taken).await {
            return None;
        }
        self.journal.lock().await.authorization.insert(
            identity.conversation_key.clone(),
            crate::journal::GrantDecision {
                outcome: crate::journal::GrantOutcome::Allowed,
                reason: Some(SAVED_LOGIN.to_owned()),
            },
        );
        Some(taken)
    }

    pub(super) async fn note_page_input(
        &self,
        identity: &RouteIdentity,
        page: Option<&CommittedDocument>,
        frame: Option<&FrameDocument>,
        target: &NonTypeClassificationRecord,
    ) {
        let input = PageInput {
            frame: frame.map(|frame| frame.frame_id.clone()),
            forms: target.input_forms.clone(),
        };
        if let Some(context) = self
            .state
            .lock()
            .await
            .contexts
            .get_mut(&identity.conversation_key)
        {
            context.login_presses.note_input(page, input);
        }
    }

    /// The person gets the browser and can change what its page holds.
    pub(crate) async fn forget_login_press(&self, identity: &RouteIdentity) {
        if let Some(context) = self
            .state
            .lock()
            .await
            .contexts
            .get_mut(&identity.conversation_key)
        {
            context.login_presses.forget();
        }
    }

    async fn person_declined(&self, identity: &RouteIdentity, press: &LoginPress) -> bool {
        let grants = self.grants.lock().await;
        let declined = grants.declined_sites();
        [&press.form.origin, &press.document.security_origin]
            .into_iter()
            .any(|origin| declined.contains(&identity.conversation_key, origin))
    }
}

/// The oldest note goes first.
const MAX_DECLINED: usize = 1024;

/// The sites that the person answered "Don't allow" about, per conversation.
///
/// Such an answer saves no rule: the next call asks again. But a login that was
/// allowed for good long ago mustn't sign a Fonso in on a site that the person
/// has just said no to, so this remembers the no until the person allows the site
/// or the conversation's browser ends.
#[derive(Debug, Default)]
pub(crate) struct DeclinedSites(Mutex<VecDeque<(String, String)>>);

impl DeclinedSites {
    pub(crate) fn note(&self, conversation: &str, origins: &[String]) {
        self.allowed(conversation, origins);
        let mut notes = self.lock();
        for origin in origins {
            if notes.len() == MAX_DECLINED {
                notes.pop_front();
            }
            notes.push_back((conversation.to_owned(), origin.clone()));
        }
    }

    pub(crate) fn allowed(&self, conversation: &str, origins: &[String]) {
        self.lock()
            .retain(|(noted, origin)| noted != conversation || !origins.contains(origin));
    }

    pub(super) fn end_conversation(&self, conversation: &str) {
        self.lock().retain(|(noted, _)| noted != conversation);
    }

    pub(crate) fn contains(&self, conversation: &str, origin: &str) -> bool {
        self.lock()
            .iter()
            .any(|(noted, declined)| noted == conversation && declined == origin)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<(String, String)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_no_lasts_until_the_site_is_allowed_or_the_conversation_ends() {
        let sites = |names: &[&str]| {
            names
                .iter()
                .map(|&name| name.to_owned())
                .collect::<Vec<_>>()
        };
        let declined = DeclinedSites::default();
        declined.note("one", &sites(&["https://a.example", "https://b.example"]));
        declined.note("two", &sites(&["https://a.example"]));
        declined.allowed("one", &sites(&["https://a.example"]));
        assert!(!declined.contains("one", "https://a.example"));
        assert!(declined.contains("one", "https://b.example"));
        assert!(declined.contains("two", "https://a.example"));
        declined.end_conversation("one");
        assert!(!declined.contains("one", "https://b.example"));
        assert!(declined.contains("two", "https://a.example"));
    }
}
