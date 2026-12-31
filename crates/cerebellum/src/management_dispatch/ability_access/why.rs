//! Why the settings were refused, as the cause that an app makes its sentence from.
//!
//! The outcomes are older than the causes and often stand for several troubles, of which
//! each has another remedy. So a cause is made from the error itself, never from the outcome.
//! The same errors reach Fonsos through `ability_use`, without a cause.

use cerebellum_ability::Token;
use cortexkit_causes::Cause;
use serde_json::{json, Value};

use super::{catalog_refusal, pick_refusal, refusal};
use crate::{
    ability_catalog::{
        copy_store::CopyInvalid, lookup::ResolutionError, reconcile::SelectionError,
    },
    ability_grants::{card_picks::PickError, MissingAbility, StoreError},
    causes::{before_any_change, beside, Code},
};

/// The saved permissions couldn't be read or changed.
pub(super) fn unusable_store(error: &StoreError, grants: bool) -> Value {
    beside(refusal(error.code()), store_cause(error, grants))
}

/// `grants` says that the person wanted to switch the ability on. Then it's known whether
/// the error came before the file was written. Switching off counts in this run even if it
/// can't be saved, so there it isn't said.
pub(super) fn store_cause(error: &StoreError, grants: bool) -> Cause {
    let (code, before_saving) = match error {
        StoreError::DataHomeUnavailable
        | StoreError::AlreadyOpen
        | StoreError::Read(_)
        | StoreError::Malformed(_)
        | StoreError::DuplicatePair => (Code::AbilityPermissionsUnreadable, true),
        // A thread that held the permissions panicked.
        StoreError::Poisoned => (Code::AbilityPermissionsUnreadable, false),
        StoreError::UnsupportedFormat(_) => (Code::AbilityPermissionsNewer, true),
        StoreError::Write(_) => (Code::AbilityPermissionsNotSaved, false),
        // An earlier removal has to be saved before anything else can be.
        StoreError::RemovalOwed => (Code::AbilityPermissionsNotSaved, true),
        StoreError::MachineUnknown => (Code::ComputerIdMissing, false),
        StoreError::AddressTaken { .. } => (Code::AddressTaken, true),
        StoreError::CatalogCommitting => (Code::AbilitiesBeingChecked, true),
    };
    if grants && before_saving {
        before_any_change(code.cause())
    } else {
        code.cause()
    }
}

/// Another package or other choices than the person saw.
pub(super) fn changed() -> Value {
    beside(refusal("ability_changed"), Code::AbilityChanged.cause())
}

pub(super) fn missing(missing: MissingAbility) -> Value {
    let code = match missing {
        MissingAbility::NotInstalled => Code::AbilityNotInstalled,
        MissingAbility::Unknown => Code::AbilityUnknown,
    };
    beside(refusal(missing.code()), code.cause())
}

/// The installed copy can't be used.
pub(super) fn unselected(error: &SelectionError) -> Value {
    beside(catalog_refusal(error.code()), selection_cause(error))
}

fn selection_cause(error: &SelectionError) -> Option<Cause> {
    let code = match error {
        SelectionError::Changed => Code::AbilityChanged,
        SelectionError::Checking => Code::AbilitiesBeingChecked,
        SelectionError::Ineligible("ability_host_unavailable") => Code::AbilityHostUnavailable,
        SelectionError::Ineligible("ability_version_revoked") => Code::AbilityVersionRevoked,
        SelectionError::Ineligible("platform_unlisted") => Code::PlatformUnlisted,
        SelectionError::Ineligible("reach_unenforceable") => Code::ReachUnenforceable,
        SelectionError::Ineligible(CopyInvalid::CODE) => Code::AbilityCopyInvalid,
        SelectionError::Ineligible(_) => return None,
    };
    Some(code.cause())
}

pub(super) fn unresolved(error: ResolutionError) -> Value {
    let cause = match &error {
        ResolutionError::Applied(error) => selection_cause(error),
        #[cfg(feature = "test-support")]
        ResolutionError::Local(_) => None,
    };
    beside(super::resolution_reply(error), cause)
}

/// Nothing can be chosen. `None` if the request has stopped.
pub(super) fn unoffered(error: PickError) -> Option<Value> {
    let cause = pick_cause(&error);
    Some(beside(pick_refusal(error)?, cause))
}

fn pick_cause(error: &PickError) -> Option<Cause> {
    match error {
        PickError::NothingToPick => Some(Code::NothingToPick.cause()),
        PickError::SetupDeclined { store } => Some(Code::StoreSetupDeclined.about(*store)),
        PickError::StoreUnavailable { token, reason } => store_reason(Token::parse(token)?, reason),
        // The settings have no card, and a request that stopped has no answer.
        PickError::CardUnsupported | PickError::CardTooLarge | PickError::Stopped => None,
    }
}

/// Every store has its own way to be missing: another app to open or to install.
fn store_reason(store: Token, reason: &str) -> Option<Cause> {
    let code = match reason {
        "source_missing" => {
            return Some(
                match store {
                    Token::Mail => Code::MailMissing,
                    Token::Messages => Code::MessagesMissing,
                    Token::Calendar => Code::CalendarMissing,
                    Token::Reminders => Code::RemindersMissing,
                    Token::Contacts => Code::ContactsMissing,
                    Token::Notes => return None,
                }
                .cause(),
            )
        }
        "setup_needed" => Code::StoreSetupNeeded,
        "permission_missing" if store == Token::Notes => return None,
        "os_unsupported" | "ability_token_unknown" => Code::StoreUnsupported,
        "ability_source_timeout" | "source_unresponsive" => Code::StoreSlow,
        "helper_unverified" | "helper_revision_mismatch" => Code::ReaderUnverified,
        "format_unrecognized" => Code::StoreFormatUnknown,
        // Nothing is wrong with the store then.
        "journal_unavailable" => return None,
        _ => Code::StoreFailed,
    };
    Some(code.about(store))
}

/// The person typed something that isn't one address.
pub(super) fn invalid_address(refused: Value) -> Value {
    beside(refused, Code::AddressInvalid.cause())
}

pub(super) fn taken_address(agent_id: &str) -> Value {
    let refused = json!({"outcome": "address_taken", "detail": {"agent_id": agent_id}});
    beside(refused, Code::AddressTaken.cause())
}

/// Access is off, but Apple Mail still has an email or a draft.
pub(super) fn unconfirmed(state: Value) -> Value {
    beside(state, Code::MailMayStillFinish.cause())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_reason_of_a_store_has_a_cause_with_the_store() {
        for (reason, code) in [
            ("setup_needed", "store_setup_needed"),
            ("os_unsupported", "store_unsupported"),
            ("ability_source_timeout", "store_slow"),
            ("source_unresponsive", "store_slow"),
            ("helper_unverified", "reader_unverified"),
            ("helper_revision_mismatch", "reader_unverified"),
            ("format_unrecognized", "store_format_unknown"),
            ("ability_source_failed", "store_failed"),
            ("a reason that comes later", "store_failed"),
        ] {
            let error = PickError::unavailable(Token::Contacts.as_str(), reason);
            let refused = unoffered(error).unwrap();
            assert_eq!(refused["causes"][0]["code"], code, "{reason}");
            assert_eq!(refused["causes"][0]["values"]["store"], "contacts");
        }
        let declined = PickError::SetupDeclined { store: Token::Mail };
        let refused = unoffered(declined).unwrap();
        assert_eq!(refused["causes"][0]["code"], "store_setup_declined");
        assert_eq!(refused["causes"][0]["values"]["store"], "mail");
    }

    /// "Try again" is offered only if nothing can have been saved.
    #[test]
    fn only_an_error_from_before_the_write_says_that_nothing_changed() {
        let started = |error: &StoreError, grants| store_cause(error, grants).started.is_some();
        let io = || std::io::Error::other("full");
        for before in [
            StoreError::Read(io()),
            StoreError::UnsupportedFormat(9),
            StoreError::CatalogCommitting,
        ] {
            assert!(started(&before, true), "{before:?}");
            assert!(!started(&before, false), "{before:?}");
        }
        for unsure in [
            StoreError::Write(io()),
            StoreError::Poisoned,
            StoreError::MachineUnknown,
        ] {
            assert!(!started(&unsure, true), "{unsure:?}");
        }
    }

    #[test]
    fn a_refusal_for_a_card_has_no_cause() {
        for error in [PickError::CardUnsupported, PickError::CardTooLarge] {
            assert!(unoffered(error).unwrap().get("causes").is_none());
        }
    }
}
