use serde::Serialize;
use serde_json::Value;

use super::{task::NotChecked, *};
use crate::mail_address::{assigned_fields, batches::Refusal};

pub(crate) struct StateRequest<'a> {
    id: &'a str,
    revision: u64,
}

impl<'a> StateRequest<'a> {
    pub(crate) fn parse(params: &'a Value) -> Option<Self> {
        Self::fields(params, "revision", 2)
    }

    fn fields(params: &'a Value, revision: &str, count: usize) -> Option<Self> {
        let fields = params.as_object().filter(|fields| fields.len() == count)?;
        Some(Self {
            id: assigned_fields::token(
                fields.get("assignment_id")?,
                assigned_fields::MAX_ASSIGNMENT,
            )?,
            revision: assigned_fields::revision(fields.get(revision)?)?,
        })
    }
}

pub(crate) struct GapRequest<'a> {
    assignment: StateRequest<'a>,
    gap_id: &'a str,
}

impl<'a> GapRequest<'a> {
    pub(crate) fn parse(params: &'a Value) -> Option<Self> {
        Some(Self {
            assignment: StateRequest::fields(params, "expected_revision", 3)?,
            gap_id: assigned_fields::token(params.get("gap_id")?, 256)?,
        })
    }
}

#[derive(Serialize)]
struct Page<'a> {
    assignment_id: &'a str,
    revision: String,
    last_checked_ms: Option<u64>,
    next_check_ms: Option<u64>,
    state: wire::Code,
    #[serde(skip_serializing_if = "Option::is_none")]
    gap: Option<Gap<'a>>,
}

#[derive(Serialize)]
struct Gap<'a> {
    assignment_id: &'a str,
    revision: String,
    gap_id: String,
    from_ms: Option<u64>,
    to_ms: Option<u64>,
}

impl Service {
    pub(crate) async fn state(&self, request: StateRequest<'_>) -> Vec<u8> {
        let StateRequest { id, revision } = request;
        let unavailable = |state: State| {
            wire::result(Page {
                assignment_id: id,
                revision: revision.to_string(),
                last_checked_ms: None,
                next_check_ms: None,
                state: state.into(),
                gap: None,
            })
        };
        let (index, route, mut page) = match self.task.cached_page(id, revision) {
            Ok(routed) => routed,
            Err(NotChecked::NotCurrent) => return wire::notice(Err(Refusal::StaleRevision)),
            Err(NotChecked::Unavailable(state)) => return unavailable(state),
            Err(NotChecked::ClockReset) => return unavailable(State::ClockWrong),
        };
        let initial = task::initial(&route);
        if initial != State::Starting {
            page.state = initial;
            page.next_check_ms = None;
        }
        // A progress write may be visible before the checker updates its view.
        // Use the saved warning, but preserve the last known warning on I/O failure.
        if let Ok(file) = self.file(id, &route) {
            let now = self.time();
            match tokio::task::spawn_blocking(move || {
                let Some(progress) = file.read().ok()? else {
                    return Some((None, false));
                };
                if progress.revision() > revision {
                    return None;
                }
                let gap = task::run::warning(&file, &progress).ok()?;
                Some((gap, now.is_none_or(|now| !progress.time_current(now))))
            })
            .await
            {
                Ok(Some((gap, clock_wrong))) => {
                    page.gap = gap;
                    if clock_wrong && initial == State::Starting {
                        page.state = State::ClockWrong;
                    }
                }
                _ => {
                    if initial == State::Starting {
                        page.state = State::Unknown;
                    }
                }
            }
        }
        if !index.current() {
            return unavailable(State::Unknown);
        }
        // A private retry timer is not a predicted successful page check.
        if !matches!(page.state, State::Starting | State::Ok) {
            page.next_check_ms = None;
        }
        wire::result(Page {
            assignment_id: id,
            revision: revision.to_string(),
            last_checked_ms: page.last_checked_ms,
            next_check_ms: page.next_check_ms,
            state: wire::Code::page(page.state),
            gap: page.gap.map(|gap| Gap {
                assignment_id: id,
                revision: revision.to_string(),
                gap_id: gap.id,
                from_ms: gap.from_ms,
                to_ms: gap.to_ms,
            }),
        })
    }

    pub(crate) async fn gap_seen(
        &self,
        request: GapRequest<'_>,
        end: Instant,
        open: Gate,
    ) -> Vec<u8> {
        #[derive(Serialize)]
        struct Ack {
            acknowledged: bool,
        }

        let StateRequest { id, revision } = request.assignment;
        let serial = self.serial(id).await;
        if !open() {
            return wire::source_unavailable(State::Unknown);
        }
        // The registry can move on between finding the route and writing. That
        // says nothing about this warning, so look again while there's time.
        let write = loop {
            let (index, route) = match self.routed(id, revision, end).await {
                Ok(routed) => routed,
                Err(NotChecked::NotCurrent) => return wire::changed_since_review(),
                Err(NotChecked::Unavailable(state)) => return wire::source_unavailable(state),
                Err(NotChecked::ClockReset) => return wire::source_unavailable(State::ClockWrong),
            };
            let Ok(file) = self.file(id, &route) else {
                return wire::source_unavailable(State::Unknown);
            };
            let gap_id = request.gap_id.to_owned();
            let (serial, asked, looked) = (serial.clone(), open.clone(), Arc::clone(&index));
            let write = tokio::task::spawn_blocking(move || {
                let _serial = serial;
                let open = || asked() && looked.current();
                if !open() {
                    return Err(());
                }
                let Some(progress) = file.read().map_err(|_| ())? else {
                    return Ok(None);
                };
                if progress.revision() > revision {
                    return Ok(None);
                }
                // The route pins the current revision. A rule edit can leave the
                // same warning on older progress until Automations next reads it.
                let proposal =
                    match progress.acknowledge_gap(file.scope(progress.revision()), &gap_id) {
                        Ok(proposal) => proposal,
                        Err(_) => return Ok(None),
                    };
                if let Some(proposal) = proposal {
                    proposal.commit_if(&file, open).map_err(|_| ())?;
                    return Ok(Some(true));
                }
                Ok(Some(false))
            })
            .await;
            if !matches!(write, Ok(Err(()))) || index.current() || !open() {
                break write;
            }
            tokio::task::yield_now().await;
        };
        match write {
            Ok(Ok(Some(changed))) => {
                if changed {
                    self.task.progress_changed(id, revision).await;
                }
                wire::result(Ack { acknowledged: true })
            }
            Ok(Ok(None)) => wire::changed_since_review(),
            _ => wire::source_unavailable(State::Unknown),
        }
    }
}
