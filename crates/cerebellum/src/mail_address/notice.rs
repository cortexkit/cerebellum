//! What an automation learns about new mail for one address.

use serde::Serialize;

use super::{cursor, reads::Reader, SourceError};

/// The whole successful reply. It says nothing about who wrote or what about:
/// the automation doesn't need that, and it comes from strangers.
#[derive(Debug, Serialize)]
pub(super) struct NewMail {
    pub address: String,
    /// What the next check continues from. Nothing else remembers it.
    pub cursor: String,
    /// The new mail this check found, never a running total.
    pub count: u32,
    /// There is more to look at, so another check should follow at once.
    pub more: bool,
}

/// Looks for mail to the reader's address that no earlier check has counted.
///
/// This doesn't count yet. It asks whether Mail can be read, reports no new mail
/// and returns a cursor that only names the permission. The finished check has to
/// - go over all inboxes from the oldest time that can still be new, up to the
///   second in which the check began, oldest first, and continue behind the
///   cursor's position if an earlier check stopped on the way;
/// - count each matching mail once and remember it in the cursor;
/// - count nothing on the first pass, whose mail was there before;
/// - stop with `more` once it has counted 50 mails, looked at as many as one
///   call may, or has no time for another page;
/// - start over, and say so in the reply, if the cursor isn't one of its own or
///   belongs to another permission.
///
/// The caller has checked the permission and checks it again before the result
/// leaves. An error never comes with a count or a cursor.
pub(super) async fn check(
    reader: &Reader<'_>,
    _cursor: Option<&str>,
) -> Result<NewMail, SourceError> {
    reader.check_state().await?;
    Ok(NewMail {
        address: reader.address.to_owned(),
        cursor: cursor::encode_notice(&reader.grant),
        count: 0,
        more: false,
    })
}
