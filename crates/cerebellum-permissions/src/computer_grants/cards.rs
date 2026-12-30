//! Choices are frozen on the raised card so an answer cannot broaden its scope.

use super::*;
use crate::agent_grants::{GrantHolder, GrantSubject};
use crate::consent_card::{ConsentOption, Fact, Fonso, Name, Phrase, Said};
use cerebellum_ability::label::{
    clean_app_description, clean_app_identifier, clean_publisher, MAX_APP_IDENTIFIER_BYTES,
    MAX_APP_NAME_BYTES,
};

/// What an app's card says about it that the app can't choose for itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppProvenance {
    /// Who published the app, taken from a verified signature or package
    /// record only, as a line that the card can show unchanged, such as one from
    /// [`clean_publisher`]. `None` is shown as unknown.
    pub publisher: Option<String>,
    /// Which program it is, as a line that the card can show unchanged, such as
    /// one from [`clean_app_identifier`]. `None` shows the identity the grant is
    /// kept under.
    pub identifier: Option<String>,
}

impl AppProvenance {
    /// The two facts for the card. They stand apart from the app's name, so a
    /// name can neither imitate them nor push them out of sight, and from each
    /// other, so a publisher's name can't show an app that isn't this one. The
    /// publisher comes first, because a program can be started from any path it
    /// likes.
    pub(crate) fn facts(&self, identity: &str) -> [Fact; 2] {
        let publisher = self
            .publisher
            .as_deref()
            .and_then(|line| finished_or(line, MAX_APP_NAME_BYTES, clean_publisher));
        let app = self
            .identifier
            .as_deref()
            .and_then(|line| finished_or(line, MAX_APP_IDENTIFIER_BYTES, clean_app_identifier))
            .or_else(|| clean_app_identifier(identity));
        let known = |line: Option<String>| line.map_or(Phrase::Unknown.into(), Said::as_written);
        [
            Fact::new(Phrase::Publisher, known(publisher)),
            Fact::new(Phrase::App, known(app)),
        ]
    }

    /// The values of [`Self::facts`]: the publisher, then the app.
    #[cfg(any(test, permission_fixtures))]
    pub fn shown(&self, identity: &str) -> [String; 2] {
        self.facts(identity)
            .map(|fact| fact.value.english().to_owned())
    }
}

/// `line` as it is when a card can show all of it, or else what `clean` makes of
/// it. Cleaning a finished line again would take its digest for text.
fn finished_or(line: &str, max: usize, clean: fn(&str) -> Option<String>) -> Option<String> {
    if line.len() <= max && clean_app_description(line).as_deref() == Some(line) {
        return Some(line.to_owned());
    }
    clean(line)
}

impl ComputerGrants {
    pub fn offered_choices(
        &self,
        caller: &GrantCaller,
        need: &GrantNeed,
        identity: Option<&AppIdentity>,
    ) -> Vec<&'static str> {
        let can_mint = caller.holder.is_some() && self.agent_grants.can_record();
        let head = matches!(caller.holder, Some(GrantHolder::Head { .. }));
        let terminal = need.is_terminal();
        let mut choices = match need {
            GrantNeed::App { .. } if can_mint => vec![ALLOW_30M],
            _ => vec![ALLOW_ONCE],
        };
        if matches!(need, GrantNeed::App { .. }) && self.offers_always(caller, need, identity) {
            choices.push(ALLOW_ALWAYS);
        }
        // Both whole-computer choices are kept in one row for each Fonso. Its
        // lasting yes doesn't cover a terminal, so the terminal's card can be
        // raised while that yes stands. An answer of 30 minutes would then
        // replace it, and the person would lose what they allowed for good.
        let keeps_lasting = terminal
            && caller
                .holder
                .as_ref()
                .is_some_and(|holder| self.agent_grants.lasting_whole_computer(holder));
        if can_mint && !keeps_lasting {
            choices.push(COMPUTER_30M);
            if head && !terminal {
                choices.push(COMPUTER_ALWAYS);
            }
        }
        choices.push(DENY);
        // The takeover card builder accepts only the grants in
        // `TAKEOVER_GRANT_CHOICES`, so a new takeover choice must be added there
        // as well or every takeover card would fail to send. The test
        // `every_takeover_card_offered_is_built_with_all_its_choices` checks
        // every holder's takeover choices against the builder.
        choices
    }

    pub(super) fn write_card_answer(
        &self,
        open: &AnsweredQuestion,
        choice: &str,
    ) -> Result<(), crate::agent_grants::AgentGrantStoreError> {
        let whole = matches!(choice, COMPUTER_30M | COMPUTER_ALWAYS);
        let always = matches!(choice, ALLOW_ALWAYS | COMPUTER_ALWAYS);
        if whole {
            self.write_agent_answer_for(open, always, true)
        } else {
            self.write_agent_answer(open, always)
        }
    }
}

pub(super) fn render_options(
    need: &GrantNeed,
    offered: &[&str],
    fonso: Option<&Fonso>,
    #[cfg(takeover_timed_approval_reviewed)] timed_app: Option<&str>,
) -> Vec<ConsentOption> {
    let app = match need {
        GrantNeed::App { display_name, .. } => display_name.as_str(),
        GrantNeed::Takeover => "the computer",
    };
    let for_a_while = || Phrase::UseAppForAWhile {
        app: Name::of_app(app),
        time: super::THIRTY_MINUTES,
    };
    offered
        .iter()
        .filter_map(|id| {
            Some(match *id {
                #[cfg(any(windows, test, permission_fixtures))]
                super::process_approval::ALLOW_RUNNING_APP => {
                    let GrantNeed::App { code, .. } = need else {
                        return None;
                    };
                    let label = if need.is_terminal() {
                        for_a_while()
                    } else {
                        Phrase::AllowUntilAppCloses
                    };
                    ConsentOption::grant(*id, label)
                        .with_detail(code.process_approval_reason().warning())
                }
                ALLOW_30M => {
                    let option = ConsentOption::grant(*id, for_a_while());
                    if need.is_shared_runtime() {
                        option.with_detail(super::shared_runtimes::WARNING)
                    } else {
                        option
                    }
                }
                ALLOW_ALWAYS => ConsentOption::grant(
                    *id,
                    Phrase::AlwaysAllowApp {
                        app: Name::of_app(app),
                    },
                ),
                ALLOW_ONCE => {
                    #[cfg(takeover_timed_approval_reviewed)]
                    if let Some(app) = timed_app {
                        return Some(ConsentOption::grant(
                            *id,
                            Phrase::AllowInAppForAWhile {
                                app: Name::of_app(app),
                                time: super::THIRTY_MINUTES,
                            },
                        ));
                    }
                    let label = if matches!(need, GrantNeed::Takeover) {
                        Phrase::AllowThisTakeoverOnce
                    } else {
                        Phrase::AllowThisCallOnce
                    };
                    ConsentOption::grant(*id, label)
                }
                COMPUTER_30M => ConsentOption::grant(
                    *id,
                    Phrase::UseComputerForAWhile {
                        time: super::THIRTY_MINUTES,
                    },
                )
                .with_detail(whole_computer_detail(need, fonso))
                .danger(),
                COMPUTER_ALWAYS => ConsentOption::grant(*id, Phrase::AlwaysAllowComputer)
                    .with_detail(Phrase::CoversEveryAppButTerminals)
                    .danger(),
                _ => return None,
            })
        })
        .collect()
}

/// What the 30 minutes for the whole computer open. They cover terminals, which
/// nothing else on the card of another app says. A terminal's own card already
/// says it as a fact.
fn whole_computer_detail(need: &GrantNeed, fonso: Option<&Fonso>) -> Said {
    let covers = Said::from(Phrase::CoversEveryApp);
    if need.is_terminal() {
        return covers;
    }
    Said::sentences([covers, super::terminal_apps::warning(fonso).into()])
}

pub(super) fn subject(
    open: &AnsweredQuestion,
    whole: bool,
) -> Result<GrantSubject, crate::agent_grants::AgentGrantStoreError> {
    if whole {
        return Ok(GrantSubject::WholeComputer);
    }
    match &open.subject {
        Subject::App {
            bundle_identity, ..
        } => Ok(GrantSubject::App(bundle_identity.clone())),
        #[cfg(any(windows, test, permission_fixtures))]
        Subject::AppProcess { .. } => {
            Err(crate::agent_grants::AgentGrantStoreError::NoMachineIdentity)
        }
        Subject::Takeover { .. } => Ok(GrantSubject::WholeComputer),
        #[cfg(takeover_timed_approval_reviewed)]
        Subject::TimedTakeover { .. } => Ok(GrantSubject::WholeComputer),
        Subject::Login { .. } => Err(crate::agent_grants::AgentGrantStoreError::NoMachineIdentity),
    }
}
