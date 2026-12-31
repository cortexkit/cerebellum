//! History of explicit settings presses that changed an ability on this computer.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Notify;

use crate::cingulate_client::{
    desk::ConsentDesk,
    features::CingulateFeatures,
    route::{CallError, CingulateRoute},
    wire::{RefusalCode, PERMISSIONS_REPORT_GIVEN, PERMISSIONS_REPORT_REMOVED},
};

mod presses;
mod store;
mod words;
use presses::Presses;
use presses::SavePress;
pub use presses::{SavePressed, SaveRows};
use store::Store;
pub use words::ReportLabel;

const MESSAGES_ABILITY: &str = "@cortexkit/ability-messages";
const MESSAGES_TITLE: &str = "Messages";

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Pressed {
    AbilityOff,
    AbilityReduced,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    ThisComputer,
    PairedComputer,
    Phone,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct By {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub place: Option<Place>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub verified: bool,
}

impl By {
    fn known(&self) -> bool {
        self.place.is_some() || self.device.is_some() || self.verified
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum HolderKind {
    Agent,
}

#[derive(Clone, Deserialize, Serialize)]
struct Holder {
    kind: HolderKind,
    agent_id: String,
}

#[derive(Clone, Deserialize, Serialize)]
struct Row {
    id: String,
    scope_label: String,
    holder: Holder,
    #[serde(
        default,
        deserialize_with = "words::read",
        skip_serializing_if = "Option::is_none"
    )]
    words: Option<Value>,
    #[serde(skip)]
    words_refused: bool,
}

impl Row {
    fn new(agent_id: &str, ability: &str, label: ReportLabel) -> Self {
        Self {
            id: ability.into(),
            scope_label: label.english,
            holder: Holder {
                kind: HolderKind::Agent,
                agent_id: agent_id.into(),
            },
            words: label.words,
            words_refused: false,
        }
    }
}

fn clear_words(rows: &mut [Row]) -> bool {
    let mut had_words = false;
    for row in rows {
        had_words |= row.words.take().is_some();
    }
    had_words
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Report {
    id: String,
    removed_at_ms: u64,
    pressed: Pressed,
    #[serde(skip_serializing_if = "Option::is_none")]
    by: Option<By>,
    rows: [Row; 1],
}

fn new_id() -> Option<String> {
    use std::fmt::Write as _;
    let mut bytes = [0; 16];
    getrandom::getrandom(&mut bytes).ok()?;
    let mut id = String::with_capacity(32);
    for byte in bytes {
        write!(id, "{byte:02x}").expect("writing to String cannot fail");
    }
    Some(id)
}

impl Report {
    pub fn new(
        (agent_id, ability): (&str, &str),
        scope_label: ReportLabel,
        pressed: Pressed,
        by: By,
        removed_at_ms: u64,
    ) -> Option<Self> {
        Some(Self {
            id: new_id()?,
            removed_at_ms,
            pressed,
            by: by.known().then_some(by),
            rows: [Row::new(agent_id, ability, scope_label)],
        })
    }

    fn params(&self) -> Value {
        let mut params = serde_json::to_value(self).expect("a report always serializes");
        params["scope"] = Value::from("this_computer");
        if self.rows[0].words_refused {
            words::strip_wire_words(&mut params);
        }
        params
    }

    fn redact_legacy_reduction(&mut self) -> bool {
        // Switching an ability off never recorded individual choices.
        if !matches!(self.pressed, Pressed::AbilityReduced) {
            return false;
        }
        // Only a built-in ID proves which store the old ability could read.
        // A Catalog ability may have changed or disappeared since the press.
        let [row] = &mut self.rows;
        let label = if row.id == MESSAGES_ABILITY {
            MESSAGES_TITLE
        } else if crate::ability_catalog::reconcile::builtin(&row.id) {
            return false;
        } else {
            "Ability"
        };
        row.scope_label = label.into();
        row.words = None;
        true
    }
}

#[derive(Default)]
pub struct Reports {
    store: Store,
    presses: Presses,
    wanted: Notify,
}

impl Reports {
    pub(crate) fn production() -> Self {
        use cerebellum_core::{format_floor::module_directory, platform_dirs::data_home};
        let Some(home) = data_home() else {
            return Self::default();
        };
        Self::at(&module_directory(&home))
    }

    pub fn at(directory: &std::path::Path) -> Self {
        Self {
            store: Store::at(directory),
            presses: Presses::at(directory),
            wanted: Notify::new(),
        }
    }

    /// Save after the permission write but before asking the sender to look.
    /// A reporting failure must not undo the operator's settings change.
    pub fn append(&self, reports: impl IntoIterator<Item = Report>) {
        if self.store.append(reports, crate::wall_clock_ms()) {
            self.look();
        }
    }

    pub fn record_save(
        &self,
        agent_id: &str,
        pressed: SavePressed,
        by: By,
        pressed_at_ms: u64,
        rows: SaveRows,
    ) {
        self.append_save(SavePress::new(agent_id, pressed, by, pressed_at_ms, rows));
    }

    fn append_save(&self, press: Option<SavePress>) {
        if let Some(press) = press {
            self.presses.append(press, crate::wall_clock_ms());
            self.look();
        }
    }

    pub(crate) fn look(&self) {
        self.wanted.notify_one();
    }

    #[cfg(any(test, permission_fixtures))]
    pub fn pending_for_test(&self) -> Vec<Value> {
        let now = crate::wall_clock_ms();
        let mut pending: Vec<_> = self.store.pending(now).iter().map(Report::params).collect();
        pending.extend(self.presses.pending(now).iter().flat_map(|press| {
            Half::ORDER
                .into_iter()
                .filter_map(move |half| press.params(half))
        }));
        pending
    }

    pub async fn keep_sending(&self, desk: &ConsentDesk) {
        self.look();
        loop {
            self.wanted.notified().await;
            self.send(desk, crate::wall_clock_ms()).await;
        }
    }

    async fn send(&self, desk: &ConsentDesk, now: u64) {
        let legacy = self.store.pending(now);
        let presses = self.presses.pending(now);
        let has_removed =
            !legacy.is_empty() || presses.iter().any(|press| press.has(Half::Removed));
        let has_given = presses.iter().any(|press| press.has(Half::Given));
        if !has_removed && !has_given {
            return;
        }
        let catalog = desk.history_offer().await;
        let removed = has_removed && self.may_send(Half::Removed, catalog);
        let given = has_given && self.may_send(Half::Given, catalog);
        if !removed && !given {
            return;
        }
        let Ok(mut route) = desk.open_history_route().await else {
            return;
        };
        // The module can have changed between the catalog read and route open.
        let removed = removed && self.may_send(Half::Removed, route.features());
        let given = given && self.may_send(Half::Given, route.features());
        for press in presses {
            for (half, offered) in [(Half::Given, given), (Half::Removed, removed)] {
                if !offered || !self.presses.contains(&press.id, half) {
                    continue;
                }
                let Some(params) = press.params(half) else {
                    continue;
                };
                match deliver(&mut *route, half, params, || {
                    self.presses.stop_words(&press.id, half)
                })
                .await
                {
                    Delivery::Done => self.presses.finish(&press.id, half),
                    Delivery::RouteLost => return,
                    Delivery::Retry => {}
                }
            }
        }
        for report in legacy {
            if !removed || !self.store.contains(&report.id) {
                continue;
            }
            match deliver(&mut *route, Half::Removed, report.params(), || {
                self.store.stop_words(&report.id)
            })
            .await
            {
                Delivery::Done => self.store.finish(&report.id),
                Delivery::RouteLost => return,
                Delivery::Retry => {}
            }
        }
    }

    fn may_send(&self, half: Half, features: Option<CingulateFeatures>) -> bool {
        match features.and_then(|features| match half {
            Half::Given => features.history_given,
            Half::Removed => features.history_removals,
        }) {
            Some(true) => true,
            Some(false) => {
                if half == Half::Removed {
                    self.store.discard();
                }
                self.presses.discard(half);
                false
            }
            None => false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Half {
    Given,
    Removed,
}

impl Half {
    #[cfg(any(test, permission_fixtures))]
    const ORDER: [Self; 2] = [Self::Given, Self::Removed];
}

enum Delivery {
    Done,
    Retry,
    RouteLost,
}

async fn deliver(
    route: &mut dyn CingulateRoute,
    half: Half,
    mut params: Value,
    words_refused: impl FnOnce(),
) -> Delivery {
    let method = match half {
        Half::Given => PERMISSIONS_REPORT_GIVEN,
        Half::Removed => PERMISSIONS_REPORT_REMOVED,
    };
    let sent_words = params["rows"]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|row| row.get("words").is_some()));
    let result = if sent_words {
        let result = route.call(method, params.clone()).await;
        if matches!(&result, Err(CallError::Refused(refused)) if !matches!(refused.code, RefusalCode::RequesterRefused)
            && (refused.words_incomplete() || invalid_params(&refused.code)))
        {
            words_refused();
            words::strip_wire_words(&mut params);
            route.call(method, params).await
        } else {
            result
        }
    } else {
        route.call(method, params).await
    };
    match result {
        Ok(result) if result["recorded"] == true => Delivery::Done,
        Err(CallError::Refused(refused)) if terminal(&refused.code) => Delivery::Done,
        // A failed route can't answer the remaining reports either.
        Err(error) if !matches!(error, CallError::Refused(_)) => Delivery::RouteLost,
        _ => Delivery::Retry,
    }
}

fn terminal(code: &RefusalCode) -> bool {
    matches!(code, RefusalCode::RequesterRefused) || invalid_params(code)
}

fn invalid_params(code: &RefusalCode) -> bool {
    matches!(code, RefusalCode::Unknown(code) if code == "invalid_params")
}

#[cfg(test)]
mod tests;
