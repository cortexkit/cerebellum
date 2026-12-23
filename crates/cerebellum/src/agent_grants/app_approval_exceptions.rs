use std::path::PathBuf;

use cerebellum_core::format_floor::DurableFormat;
use serde::{Deserialize, Serialize};

use super::{storage::save_private_atomic, AgentGrantStoreError};

pub(crate) const APP_APPROVAL_EXCEPTIONS_FORMAT: DurableFormat =
    DurableFormat::new("app-approval-exceptions", 1);

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Exception {
    agent_id: String,
    app: String,
    withdrawn_at_ms: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct State {
    version: u64,
    exceptions: Vec<Exception>,
}

pub(super) struct AppApprovalExceptions {
    path: Option<PathBuf>,
    state: Result<State, AgentGrantStoreError>,
}

impl AppApprovalExceptions {
    fn empty() -> State {
        State {
            version: APP_APPROVAL_EXCEPTIONS_FORMAT.version,
            exceptions: Vec::new(),
        }
    }

    pub(super) fn in_memory() -> Self {
        Self {
            path: None,
            state: Ok(Self::empty()),
        }
    }

    pub(super) fn beside_grants(grants: &std::path::Path) -> Self {
        let path = grants.with_file_name("app-approval-exceptions.json");
        let state = match crate::permission_files::open(&path) {
            Ok(file) => serde_json::from_reader::<_, State>(file)
                .map_err(|error| AgentGrantStoreError::Corrupt {
                    detail: error.to_string(),
                })
                .and_then(|state| {
                    if state.version != APP_APPROVAL_EXCEPTIONS_FORMAT.version {
                        return Err(AgentGrantStoreError::UnknownVersion {
                            found: state.version,
                        });
                    }
                    if state
                        .exceptions
                        .iter()
                        .any(|row| row.agent_id.is_empty() || row.app.is_empty())
                    {
                        return Err(AgentGrantStoreError::Corrupt {
                            detail: "app exception without an agent or app identity".into(),
                        });
                    }
                    Ok(state)
                }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::empty()),
            Err(error) => Err(AgentGrantStoreError::Unreadable {
                detail: error.to_string(),
            }),
        };
        Self {
            path: Some(path),
            state,
        }
    }

    pub(super) fn may_grant(&self, agent_id: &str, app: &str) -> bool {
        self.state.as_ref().is_ok_and(|state| {
            !state
                .exceptions
                .iter()
                .any(|row| row.agent_id == agent_id && row.app == app)
        })
    }

    pub(super) fn withdraw(
        &mut self,
        agent_id: &str,
        app: &str,
        now_ms: u64,
    ) -> Result<(), AgentGrantStoreError> {
        let mut next = self
            .state
            .as_ref()
            .map_err(Clone::clone)?
            .exceptions
            .clone();
        next.retain(|row| row.agent_id != agent_id || row.app != app);
        next.push(Exception {
            agent_id: agent_id.into(),
            app: app.into(),
            withdrawn_at_ms: now_ms,
        });
        self.save(next)
    }

    pub(super) fn clear(&mut self, agent_id: &str, app: &str) {
        let Ok(current) = &self.state else { return };
        let mut next = current.exceptions.clone();
        next.retain(|row| row.agent_id != agent_id || row.app != app);
        if next.len() != current.exceptions.len() {
            // The approved grant is already stored. If we cannot remove the
            // exception, keep requiring a card after that grant ends.
            let _ = self.save(next);
        }
    }

    pub(super) fn agents(&self) -> Vec<String> {
        self.state.as_ref().map_or_else(
            |_| Vec::new(),
            |state| {
                state
                    .exceptions
                    .iter()
                    .map(|row| row.agent_id.clone())
                    .collect()
            },
        )
    }

    /// Remove all exceptions of an agent that no longer exists. Returns how
    /// many there were.
    pub(super) fn remove_agent(&mut self, agent_id: &str) -> Result<usize, AgentGrantStoreError> {
        let current = &self.state.as_ref().map_err(Clone::clone)?.exceptions;
        let before = current.len();
        let mut next = current.clone();
        next.retain(|row| row.agent_id != agent_id);
        let removed = before - next.len();
        if removed > 0 {
            self.save(next)?;
        }
        Ok(removed)
    }

    fn save(&mut self, exceptions: Vec<Exception>) -> Result<(), AgentGrantStoreError> {
        let next = State {
            version: APP_APPROVAL_EXCEPTIONS_FORMAT.version,
            exceptions,
        };
        if let Some(path) = self.path.as_deref() {
            let failed = |error: &dyn std::fmt::Display| AgentGrantStoreError::WriteFailed {
                detail: format!("app approval exceptions: {error}"),
            };
            let bytes = serde_json::to_vec_pretty(&next).map_err(|error| failed(&error))?;
            save_private_atomic(path, &bytes).map_err(|error| failed(&error))?;
        }
        self.state = Ok(next);
        Ok(())
    }
}
