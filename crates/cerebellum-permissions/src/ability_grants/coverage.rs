use std::collections::BTreeMap;

use cerebellum_ability::{address::same_pick, Token};

use super::{scope_keys, AppCommandReach, AppReach, GrantRow, Picks, Reach};

/// Dispatch authority for a covering row, projected onto the current version.
#[derive(Debug, Eq, PartialEq)]
pub struct AllowedReach {
    apps: Vec<AppReach>,
    sites: Vec<String>,
    stores: BTreeMap<String, Vec<String>>,
    app_commands: Vec<AppCommandReach>,
    mail_address: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OutOfReach;

impl OutOfReach {
    pub const fn code(self) -> &'static str {
        "ability_out_of_reach"
    }
}

impl AllowedReach {
    pub fn apps(&self) -> Result<&[AppReach], OutOfReach> {
        nonempty(&self.apps)
    }

    pub fn sites(&self) -> Result<&[String], OutOfReach> {
        nonempty(&self.sites)
    }

    pub fn store_ids(&self, token: &str) -> Result<&[String], OutOfReach> {
        nonempty(self.stores.get(token).ok_or(OutOfReach)?)
    }

    pub fn app_commands(&self) -> Result<&[AppCommandReach], OutOfReach> {
        nonempty(&self.app_commands)
    }

    /// The one email address whose mail may be read.
    pub fn mail_address(&self) -> Result<&str, OutOfReach> {
        self.mail_address.as_deref().ok_or(OutOfReach)
    }
}

fn nonempty<T>(values: &[T]) -> Result<&[T], OutOfReach> {
    if values.is_empty() {
        Err(OutOfReach)
    } else {
        Ok(values)
    }
}

impl GrantRow {
    /// Compare the full reach, not the picks. A narrower version can still be
    /// covered even though its reach digest changed.
    /// `acts` is true if any operation in the current version acts. Which ones a
    /// row doesn't say. An update that adds or changes one removes the row when it
    /// is installed (see the installation commit in `ability_catalog::reconcile`),
    /// so a row that is still here covers them.
    pub fn covers(&self, current: &Reach, acts: bool) -> bool {
        (self.acts_allowed || !acts)
            && current.apps.iter().all(|app| self.reach.apps.contains(app))
            && current
                .sites
                .iter()
                .all(|site| self.reach.sites.contains(site))
            && current
                .stores
                .iter()
                .all(|token| self.reach.stores.contains(token))
            && current
                .app_commands
                .iter()
                .all(|command| self.reach.app_commands.contains(command))
            && (self.reach.mail_address || !current.mail_address)
    }

    /// Return the old picks still offered by the new reach and fresh listings.
    /// This does not confer authority, even when the row no longer covers.
    pub fn preselected_picks(
        &self,
        current: &Reach,
        mut store_id_is_listed: impl FnMut(&str, &str) -> bool,
    ) -> Picks {
        let AllowedReach {
            apps,
            sites,
            mut stores,
            ..
        } = self.picked_reach(current);
        stores.retain(|token, ids| {
            ids.retain(|id| store_id_is_listed(token, id));
            !ids.is_empty()
        });
        Picks {
            mail_address: None,
            apps: apps.into_iter().map(|app| app.title).collect(),
            sites,
            stores,
        }
    }

    /// The stores in `current` this row already reached or picked, under any
    /// name, including a row an earlier build saved. Whatever survives of such
    /// a grant, nothing is preselected for these scopes: a default such as
    /// "All chats" is only for a scope this agent was never granted. Whether
    /// the row still covers does not matter.
    pub fn scopes_granted_before(&self, current: &Reach) -> Vec<Token> {
        current
            .stores
            .iter()
            .filter_map(|store| Token::parse(store))
            .filter(|token| {
                let earlier = scope_keys::earlier_name(*token);
                [Some(token.as_str()), earlier]
                    .into_iter()
                    .flatten()
                    .any(|name| {
                        self.reach.stores.iter().any(|store| store == name)
                            || self.picks.stores.contains_key(name)
                    })
            })
            .collect()
    }

    pub fn allowed_reach(&self, current: &Reach, acts: bool) -> Option<AllowedReach> {
        self.covers(current, acts)
            .then(|| self.picked_reach(current))
    }

    fn picked_reach(&self, current: &Reach) -> AllowedReach {
        AllowedReach {
            apps: current
                .apps
                .iter()
                .filter(|app| self.picks.apps.contains(&app.title) && self.reach.apps.contains(app))
                .cloned()
                .collect(),
            sites: current
                .sites
                .iter()
                .filter(|site| self.picks.sites.contains(site) && self.reach.sites.contains(site))
                .cloned()
                .collect(),
            stores: self
                .picks
                .stores
                .iter()
                .filter(|(token, ids)| {
                    !ids.is_empty()
                        && self.reach.stores.contains(token)
                        && current.stores.contains(token)
                })
                .map(|(token, ids)| (token.clone(), ids.clone()))
                .collect(),
            // Command picks are all-or-nothing. The covering reach records
            // the complete authorized list without separate saved picks.
            app_commands: current
                .app_commands
                .iter()
                .filter(|command| self.reach.app_commands.contains(command))
                .cloned()
                .collect(),
            mail_address: self
                .picks
                .mail_address
                .clone()
                .filter(|_| self.reach.mail_address && current.mail_address),
        }
    }
}

impl Picks {
    /// Whether the `saved` picks of the same reach already allow all of these.
    ///
    /// The id covering a whole store allows every place in it, because its
    /// reader then lets everything through, and only a filtered part of that
    /// for single places. Saved next to other ids it allows nothing, because the
    /// reader refuses that mix. A single place never allows the whole store.
    pub fn within(&self, saved: &Self) -> bool {
        let stores_within = self.stores.iter().all(|(store, ids)| {
            let covering =
                Token::parse(store).and_then(|token| token.info().scope_check.covering_id());
            let Some(saved) = saved.stores.get(store) else {
                return ids.is_empty();
            };
            if covering.is_some_and(|all| saved.iter().any(|id| id == all)) {
                return saved.len() == 1;
            }
            ids.iter().all(|id| {
                // An address may be saved in an older spelling.
                saved.contains(id)
                    || covering.is_some() && saved.iter().any(|saved| same_pick(saved, id))
            })
        });
        stores_within
            && self.apps.iter().all(|app| saved.apps.contains(app))
            && self.sites.iter().all(|site| saved.sites.contains(site))
            && self.mail_address == saved.mail_address
    }
}
