//! Reports that an explicit settings press took away a permission on this computer.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Notify;

use crate::cingulate_client::{
    desk::ConsentDesk,
    route::CallError,
    wire::{RefusalCode, PERMISSIONS_REPORT_REMOVED},
};

mod store;
use store::Store;

const MESSAGES_ABILITY: &str = "@cortexkit/ability-messages";
const MESSAGES_TITLE: &str = "Messages";
pub(crate) const ALL_CHATS_LABEL: &str = "All chats";

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Pressed {
    AbilityOff,
    AbilityReduced,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Place {
    ThisComputer,
    PairedComputer,
    Phone,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct By {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) place: Option<Place>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) device: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) verified: bool,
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
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Report {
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
    pub(crate) fn new(
        (agent_id, ability): (&str, &str),
        scope_label: String,
        pressed: Pressed,
        by: By,
        removed_at_ms: u64,
    ) -> Option<Self> {
        Some(Self {
            id: new_id()?,
            removed_at_ms,
            pressed,
            by: by.known().then_some(by),
            rows: [Row {
                id: ability.into(),
                scope_label,
                holder: Holder {
                    kind: HolderKind::Agent,
                    agent_id: agent_id.into(),
                },
            }],
        })
    }

    fn params(&self) -> Value {
        let mut params = serde_json::to_value(self).expect("a report always serializes");
        params["scope"] = Value::from("this_computer");
        params
    }

    fn redact_legacy_messages_label(&mut self) -> bool {
        let [row] = &mut self.rows;
        // Old rows carry only an ability id and display text. A known Messages
        // row can keep an exact safe phrase, but cannot recover a chat count
        // from a name or tell whether a differently named ability read chats.
        if row.id == MESSAGES_ABILITY && !safe_messages_label(&row.scope_label) {
            row.scope_label = MESSAGES_TITLE.into();
            return true;
        }
        false
    }
}

fn safe_messages_label(label: &str) -> bool {
    if label == MESSAGES_TITLE {
        return true;
    }
    let Some(detail) = label.strip_prefix("Messages: ") else {
        return false;
    };
    matches!(detail, ALL_CHATS_LABEL | "1 chat")
        || detail.strip_suffix(" chats").is_some_and(|digits| {
            digits
                .parse::<usize>()
                .is_ok_and(|count| count > 1 && count.to_string() == digits)
        })
}

#[derive(Default)]
pub(crate) struct Reports {
    store: Store,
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

    pub(crate) fn at(directory: &std::path::Path) -> Self {
        Self {
            store: Store::at(directory),
            wanted: Notify::new(),
        }
    }

    /// Save after the permission write but before asking the sender to look.
    /// A reporting failure must not undo the operator's settings change.
    pub(crate) fn append(&self, reports: impl IntoIterator<Item = Report>) {
        if self.store.append(reports, crate::wall_clock_ms()) {
            self.look();
        }
    }

    pub(crate) fn look(&self) {
        self.wanted.notify_one();
    }

    #[cfg(test)]
    pub(crate) fn pending_for_test(&self) -> Vec<Value> {
        self.store
            .pending(crate::wall_clock_ms())
            .iter()
            .map(Report::params)
            .collect()
    }

    pub(crate) async fn keep_sending(&self, desk: &ConsentDesk) {
        self.look();
        loop {
            self.wanted.notified().await;
            self.send(desk, crate::wall_clock_ms()).await;
        }
    }

    async fn send(&self, desk: &ConsentDesk, now: u64) {
        let pending = self.store.pending(now);
        if pending.is_empty() {
            return;
        }
        match desk.history_offer().await {
            Some(true) => {}
            Some(false) => return self.store.discard(),
            None => return,
        }
        let Ok(mut route) = desk.open_history_route().await else {
            return;
        };
        // The module can have changed between the catalog read and route open.
        match route.features().and_then(|f| f.history_removals) {
            Some(true) => {}
            Some(false) => return self.store.discard(),
            None => return,
        }
        for report in pending {
            if !self.store.contains(&report.id) {
                continue;
            }
            match route
                .call(PERMISSIONS_REPORT_REMOVED, report.params())
                .await
            {
                Ok(result) if result["recorded"] == true => self.store.finish(&report.id),
                Err(CallError::Refused(refused)) if terminal(&refused.code) => {
                    self.store.finish(&report.id);
                }
                // A failed route can't answer the remaining reports either.
                Err(error) if !matches!(error, CallError::Refused(_)) => break,
                _ => {}
            }
        }
    }
}

fn terminal(code: &RefusalCode) -> bool {
    matches!(code, RefusalCode::RequesterRefused)
        || matches!(code, RefusalCode::Unknown(code) if code == "invalid_params")
}

#[cfg(test)]
mod tests;
