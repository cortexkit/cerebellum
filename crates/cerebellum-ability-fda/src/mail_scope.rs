use std::collections::BTreeSet;

use cerebellum_ability::{mailboxes::is_account_id, BoundScope};
use cerebellum_macos::ability_store::SqliteReader;

use super::{bounded_id, mailboxes, manifest, sql_error, ErrorCode, Result, FAILED};

/// Resolve the picks against this transaction's view of the Envelope Index.
/// Account names and the optional Accounts database play no part in access.
pub(super) fn readable_mailboxes(
    reader: &SqliteReader,
    scope: &BoundScope,
) -> Result<BTreeSet<String>> {
    let mut readable = BTreeSet::new();
    if scope.ids().iter().any(|id| is_account_id(id)) {
        let mut found = BTreeSet::new();
        for id in mailboxes(reader)? {
            if is_account_id(&id) {
                continue;
            }
            if let Some(account) = cerebellum_ability::mailboxes::account_id(&id) {
                if scope.contains(&account) {
                    found.insert(account);
                }
            }
            if scope.contains(&id) {
                found.insert(id.clone());
            }
            if scope.contains_container(&id) && !readable.insert(id) {
                return Err(FAILED);
            }
        }
        if found.len() != scope.ids().len() {
            return Err(ErrorCode::AbilityScopeStale);
        }
    } else {
        // Keep exact scopes exact, without scanning or loading unrelated URLs.
        // Sixteen parameters fit the SQLite reader and cut down on prepares
        // and scans when an answer names hundreds of individual mailboxes.
        let ids: Vec<_> = scope.ids().iter().map(String::as_str).collect();
        for batch in ids.chunks(16) {
            let mut params = [None; 16];
            for (bound, id) in params.iter_mut().zip(batch) {
                *bound = Some(*id);
            }
            let mut duplicate = false;
            reader
                .query(manifest::MAILBOX_BY_URL_BATCH, params, |row| {
                    duplicate |= !readable.insert(bounded_id(row, 0)?);
                    Ok(())
                })
                .map_err(sql_error)?;
            if duplicate {
                return Err(FAILED);
            }
        }
        if readable.len() != ids.len() {
            return Err(ErrorCode::AbilityScopeStale);
        }
    }
    Ok(readable)
}
