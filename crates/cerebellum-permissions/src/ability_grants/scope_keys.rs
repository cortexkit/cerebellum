//! Saved names for the store scope whose picks changed meaning on macOS.
//!
//! Earlier macOS builds saved Messages picks as chat ids, under the public
//! read token. Messages now picks addresses or `all`. A saved id must never be
//! read with the new meaning, even when its text happens to match a new id (an
//! old chat id can be literally `all` or start with `h:`), so the two meanings
//! are kept apart where the grant file is read and written:
//!
//! - A grant made now for the scope is saved under a private name such as
//!   `macos:messages.people/v1`. No package can name it, so an earlier build
//!   reading the file never takes it as a grant of the public token.
//! - A row an earlier build saved keeps the public token on disk, byte for
//!   byte. In memory it carries an inactive name that no reach contains, so it
//!   covers nothing. It stays only so the settings page and the turn-on card can
//!   show that the scope must be picked again.
//!
//! The catalog's pending installation record holds grant rows too, and uses the
//! same saved names; see `CatalogRowEffect`.
//!
//! Everything else in memory, including new grants, coverage and settlement,
//! uses the public tokens. Other platforms and every other scope, Mail's
//! mailbox picks included, are read and written unchanged.

use std::borrow::Cow;

use cerebellum_ability::{Platform, Token};

use super::{GrantRow, Reach};

struct ChangedScope {
    token: Token,
    /// The name a grant made now for this scope is saved under.
    saved: &'static str,
    /// The in-memory name for this scope in a row an earlier build saved.
    /// The spaces keep it outside the token grammar, so no reach can contain it.
    earlier: &'static str,
}

const MACOS_CHANGED: [ChangedScope; 1] = [ChangedScope {
    token: Token::Messages,
    saved: "macos:messages.people/v1",
    earlier: "earlier macos cap/messages.read@1",
}];

/// A private name that only development builds saved: they changed what Mail's
/// picks mean, and that change was withdrawn. Nothing saves it any more. It is
/// kept unchanged in memory and on disk, where no reach contains it, so a row
/// with it covers no mail and Mail must be picked again.
struct RetiredScope {
    token: Token,
    saved: &'static str,
}

const MACOS_RETIRED: [RetiredScope; 1] = [RetiredScope {
    token: Token::Mail,
    saved: "macos:mail.accounts/v1",
}];

/// Every private saved name starts with this. One that is neither a changed
/// nor a retired scope's name is refused.
const PRIVATE_PREFIX: &str = "macos:";

fn changed(platform: Platform) -> &'static [ChangedScope] {
    match platform {
        Platform::MacOs => &MACOS_CHANGED,
        Platform::Windows | Platform::Linux => &[],
    }
}

/// The text an option id hashes in place of the token. For a changed scope it
/// is the private saved name, so no option id from an offer made with the
/// earlier meaning names an option in a current offer.
pub(super) fn option_domain(token: Token, platform: Platform) -> &'static str {
    changed(platform)
        .iter()
        .find(|scope| scope.token == token)
        .map_or_else(|| token.as_str(), |scope| scope.saved)
}

fn names(row: &GrantRow) -> impl Iterator<Item = &String> {
    row.reach.stores.iter().chain(row.picks.stores.keys())
}

/// The saved name for an in-memory one, if it differs.
fn saved_name(scopes: &[ChangedScope], name: &str) -> Option<&'static str> {
    scopes.iter().find_map(|scope| {
        if name == scope.token.as_str() {
            Some(scope.saved)
        } else if name == scope.earlier {
            Some(scope.token.as_str())
        } else {
            None
        }
    })
}

/// The in-memory name for a saved one, if it differs.
fn loaded_name(scopes: &[ChangedScope], name: &str) -> Option<&'static str> {
    scopes.iter().find_map(|scope| {
        if name == scope.token.as_str() {
            Some(scope.earlier)
        } else if name == scope.saved {
            Some(scope.token.as_str())
        } else {
            None
        }
    })
}

/// Rename in place. The picks map is rebuilt only when one of its keys changes.
fn rename(row: &mut GrantRow, name: impl Fn(&str) -> Option<&'static str>) {
    for store in &mut row.reach.stores {
        if let Some(renamed) = name(store) {
            *store = renamed.into();
        }
    }
    if row.picks.stores.keys().any(|store| name(store).is_some()) {
        row.picks.stores = std::mem::take(&mut row.picks.stores)
            .into_iter()
            .map(|(store, ids)| (name(&store).map_or(store, str::to_owned), ids))
            .collect();
    }
}

/// Turn a row as saved into its in-memory form. A name that is neither a
/// known private name nor plain, or a scope saved under both its private and
/// its public name, cannot be read safely, so the whole file is refused. The
/// error never repeats the name: the file's contents stay out of diagnostics.
pub(super) fn load(row: &mut GrantRow, platform: Platform) -> Result<(), &'static str> {
    let scopes = changed(platform);
    if scopes.is_empty() {
        return Ok(());
    }
    if names(row).any(|name| {
        (name.starts_with(PRIVATE_PREFIX)
            && !scopes.iter().any(|scope| scope.saved == *name)
            && !MACOS_RETIRED.iter().any(|scope| scope.saved == *name))
            || scopes.iter().any(|scope| scope.earlier == *name)
    }) {
        return Err("a store is saved under an unknown private name");
    }
    let both_names = |token: Token, saved: &str| {
        names(row).any(|name| name == token.as_str()) && names(row).any(|name| name == saved)
    };
    if scopes
        .iter()
        .any(|scope| both_names(scope.token, scope.saved))
        || MACOS_RETIRED
            .iter()
            .any(|scope| both_names(scope.token, scope.saved))
    {
        return Err("a store is saved under both its earlier and its current name");
    }
    if names(row).any(|name| loaded_name(scopes, name).is_some()) {
        rename(row, |name| loaded_name(scopes, name));
    }
    Ok(())
}

/// The saved form of an in-memory row: a current grant goes under its private
/// name, and a row an earlier build saved gets its original names back. A
/// row with neither is borrowed as it is.
pub(super) fn saved_form(row: &GrantRow, platform: Platform) -> Cow<'_, GrantRow> {
    let scopes = changed(platform);
    if !names(row).any(|name| saved_name(scopes, name).is_some()) {
        return Cow::Borrowed(row);
    }
    let mut row = row.clone();
    rename(&mut row, |name| saved_name(scopes, name));
    Cow::Owned(row)
}

/// The inactive in-memory names, each with the scope it was saved for.
fn inactive() -> impl Iterator<Item = (Token, &'static str)> {
    MACOS_CHANGED
        .iter()
        .map(|scope| (scope.token, scope.earlier))
        .chain(MACOS_RETIRED.iter().map(|scope| (scope.token, scope.saved)))
}

/// The name a row an earlier macOS build saved carries for `token` in memory.
pub(super) fn earlier_name(token: Token) -> Option<&'static str> {
    inactive()
        .find(|(inactive, _)| *inactive == token)
        .map(|(_, name)| name)
}

impl GrantRow {
    /// The scopes in `current` that this row picked with an earlier meaning.
    /// The row grants nothing for them; they must be picked again, and nothing
    /// is preselected for them.
    pub fn scopes_to_pick_again(&self, current: &Reach) -> Vec<Token> {
        inactive()
            .filter(|(token, inactive)| {
                current.stores.iter().any(|store| store == token.as_str())
                    && names(self).any(|name| name == inactive)
            })
            .map(|(token, _)| token)
            .collect()
    }
}
