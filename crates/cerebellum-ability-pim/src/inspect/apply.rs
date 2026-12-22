//! Makes one approved change: resolves every approved fact again in a new
//! framework store, changes the object those facts were read from, saves it
//! once, and reads the result back from another new store.
//!
//! Two limits that nothing here can remove:
//!
//! - EventKit and Contacts have no compare-and-save. Another program can still
//!   change the item between the fetch in this request and its save.
//! - What iCloud, Google or Exchange accounts do to a saved item, added alerts
//!   included, is unverified. The desk driver, a program a person starts by
//!   hand to try real saves, uses only a local source that syncs with nothing,
//!   so a passing run is no proof for those accounts.

use std::time::Instant;

use cerebellum_ability::helper_server::pim_changes::{
    check_inspection, expected_result, ApplyArgs, ApplyReply,
};
use cerebellum_macos::{
    ability_store::{FrameworkError, SaveError},
    system_time_zone_name,
};

use super::{readback::Lookup, *};

mod native;
mod plan;

use plan::{planned_write, Write};

pub(crate) fn request(
    framework: &impl PimFramework,
    request: PimChangeRequest,
    deadline: Instant,
) -> ApplyReply {
    let refused = |code| ApplyReply::Refused { code };
    let (change, scope) = match request.decode() {
        Ok(decoded) => decoded,
        Err(code) => return refused(code),
    };
    let PimChangeRequest::Apply { args, .. } = request else {
        return refused(ChangeRefusal::InvalidRequest);
    };
    if permission(framework, scope.token()) != PermissionStatus::Granted {
        return refused(ChangeRefusal::HelperUnavailable);
    }
    framework.apply(&change, &scope, &args, deadline)
}

pub(crate) fn open_and_apply(
    change: &Change,
    scope: &BoundScope,
    args: &ApplyArgs,
    deadline: Instant,
) -> ApplyReply {
    let in_time = || Instant::now() < deadline;
    let zone = system_time_zone_name();
    let zone = zone.as_deref();
    match scope.token() {
        Token::Calendar | Token::Reminders => {
            apply_change(change, scope, args, zone, in_time, EventStore::open)
        }
        Token::Contacts => apply_change(change, scope, args, zone, in_time, ContactsStore::open),
        _ => ApplyReply::Refused {
            code: ChangeRefusal::InvalidRequest,
        },
    }
}

/// One newly opened framework store.
trait ChangeStore {
    type Target<'store>
    where
        Self: 'store;

    fn resolve<'store>(
        &'store self,
        change: &Change,
        scope: &BoundScope,
    ) -> InspectResult<Resolved<Self::Target<'store>>>;

    /// Call the framework save at most once for this target, and return the
    /// framework's identifier of the saved or removed item.
    fn save<'store>(
        &'store self,
        target: Self::Target<'store>,
        write: Write,
    ) -> Result<String, SaveError>;

    fn lookup(&self, change: &Change, framework_id: &str) -> Lookup;
}

fn apply_change<S: ChangeStore>(
    change: &Change,
    scope: &BoundScope,
    args: &ApplyArgs,
    zone: Option<&str>,
    in_time: impl FnOnce() -> bool,
    open: impl Fn() -> S,
) -> ApplyReply {
    let refused = |code| ApplyReply::Refused { code };
    let store = open();
    let (before, target, write) = match prepare(&store, change, scope, args, zone) {
        Ok(prepared) => prepared,
        Err(code) => return refused(code),
    };
    // After the deadline the dispatcher has already answered that the outcome
    // is unknown. Don't start a save nobody waits for.
    if !in_time() {
        return refused(ChangeRefusal::HelperUnavailable);
    }
    // The target is consumed here, so no path can save it a second time.
    let framework_id = match store.save(target, write) {
        Ok(id) => id,
        Err(SaveError::NotStarted) => return refused(ChangeRefusal::NotSaved),
        Err(SaveError::Reported(error)) if save_was_rejected(&error) => {
            return refused(ChangeRefusal::NotSaved)
        }
        Err(SaveError::Reported(_)) => return ApplyReply::Unknown,
    };
    readback::verify_after_save(
        change,
        &args.expected,
        before.as_ref(),
        &framework_id,
        || Some(open()),
        |fresh, id| fresh.lookup(change, id),
    )
}

type Prepared<T> = (Option<readback::NativeItem>, T, Write);

/// Everything that can still refuse the change without having saved anything.
fn prepare<'store, S: ChangeStore>(
    store: &'store S,
    change: &Change,
    scope: &BoundScope,
    args: &ApplyArgs,
    zone: Option<&str>,
) -> InspectResult<Prepared<S::Target<'store>>> {
    let resolved = store.resolve(change, scope).map_err(|code| match code {
        // No fact was read at all, or the calendar holds birthdays or a
        // subscription and never permits a change.
        ChangeRefusal::HelperUnavailable | ChangeRefusal::KindMismatch => code,
        // An approved fact can no longer be read, such as an item that was
        // deleted or moved to another place.
        _ => ChangeRefusal::ItemChanged,
    })?;
    if resolved.inspection != args.approved {
        return Err(ChangeRefusal::ItemChanged);
    }
    check_inspection(change, scope, &resolved.inspection)?;
    if expected_result(change, &resolved.inspection)? != args.expected {
        // The facts agree, so the host derived another result from them.
        return Err(ChangeRefusal::InvalidRequest);
    }
    let write = planned_write(change, &args.expected, resolved.before.as_ref(), zone)?;
    Ok((resolved.before, resolved.target, write))
}

/// EKErrorDomain codes that Apple documents as a rejected save: the event or
/// calendar is read-only or doesn't take this kind of item, a value is
/// missing or invalid, or access is denied.
const REJECTED_BY_EVENT_KIT: &[isize] = &[
    0,  // eventNotMutable
    1,  // noCalendar
    2,  // noStartDate
    3,  // noEndDate
    4,  // datesInverted
    6,  // calendarReadOnly
    9,  // startDateTooFarInFuture
    11, // objectBelongsToDifferentStore
    13, // invalidSpan
    16, // calendarIsImmutable
    19, // structuredLocationsNotSupported
    20, // reminderLocationsNotSupported
    21, // alarmProximityNotSupported
    22, // calendarDoesNotAllowEvents
    23, // calendarDoesNotAllowReminders
    28, // procedureAlarmsNotMutable
    29, // eventStoreNotAuthorized
];

/// CNErrorDomain codes that Apple documents as a rejected save. A missing
/// record or parent (200 and 204) is left out: when a new contact is also
/// added to a group, those codes don't say whether the contact was added.
const REJECTED_BY_CONTACTS: &[isize] = &[
    100, // authorizationDenied
    101, // noAccessableWritableContainers
    201, // insertedRecordAlreadyExists
    206, // recordNotWritable
    207, // parentContainerNotWritable
    300, // validationMultipleErrors
    301, // validationTypeMismatch
];

/// Whether this error means that nothing was saved. For any other error the
/// save may have happened.
fn save_was_rejected(error: &FrameworkError) -> bool {
    match error.domain.as_str() {
        "EKErrorDomain" => REJECTED_BY_EVENT_KIT.contains(&error.code),
        "CNErrorDomain" => REJECTED_BY_CONTACTS.contains(&error.code),
        _ => false,
    }
}

#[cfg(test)]
mod tests;
