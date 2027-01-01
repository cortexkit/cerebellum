//! The change flow speaks to a source, not to the app or helper it uses.

use std::{collections::BTreeSet, future::Future, sync::Arc};

use cerebellum_ability::{
    helper_server::pim_changes::{
        ApplyArgs, ExpectedResult, InspectReply, Inspection, PimChangeRequest,
    },
    Token,
};
use serde_json::{json, Value};

use crate::{
    ability::call::AbilityCall,
    ability_helper::change_turn::{
        ApplyFrame, ApplyOutcome, ChangeDeadline, ChangeSession, ChangeStop, ChangeTurn,
        ChangeTurns, FrameError, Handoff, InspectFrame, NotSent,
    },
};

#[derive(Clone)]
pub(crate) struct ChangeRequest {
    pub token: Token,
    pub op: String,
    pub input: Value,
    pub scope: BTreeSet<String>,
}

#[cfg(all(notes_reviewed, organizer_changes_reviewed))]
use crate::notes_port::turns::{NotesSession, NotesTurn, NotesTurns};

pub(crate) enum ChangeSource {
    Helper(Arc<ChangeTurns>),
    #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
    Notes(Arc<NotesTurns>),
}

pub(super) enum InspectChange {
    Helper(InspectFrame),
    #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
    Notes(ChangeRequest),
}

pub(super) enum ApplyChange {
    Helper(ApplyFrame),
    #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
    Notes(ExpectedResult),
}

pub(super) enum ChangeTurnSource {
    Helper(ChangeTurn),
    #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
    Notes(NotesTurn),
}

pub(crate) enum OpenChange {
    Helper(ChangeSession),
    #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
    Notes(NotesSession),
}

impl ChangeSource {
    pub(super) fn inspect_frame(
        &self,
        request: ChangeRequest,
    ) -> Result<InspectChange, FrameError> {
        match self {
            #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
            Self::Notes(_) => Ok(InspectChange::Notes(request)),
            Self::Helper(_) => InspectFrame::new(&PimChangeRequest::Inspect {
                token: request.token,
                op: request.op,
                args: request.input,
                scope: json!({request.token.info().scope_key: request.scope}),
            })
            .map(InspectChange::Helper),
        }
    }

    pub(super) async fn inspect(
        &self,
        request: &InspectChange,
        deadline: ChangeDeadline,
        gate: &Arc<dyn AbilityCall>,
    ) -> Result<InspectReply, ChangeStop> {
        match (self, request) {
            (Self::Helper(turns), InspectChange::Helper(frame)) => {
                turns.inspect(frame, deadline, gate.as_ref()).await
            }
            #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
            (Self::Notes(turns), InspectChange::Notes(request)) => {
                turns.inspect(request.clone(), deadline, gate.clone()).await
            }
            #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
            _ => Err(ChangeStop::SourceRefused("internal_error")),
        }
    }

    pub(super) async fn take(
        &self,
        deadline: ChangeDeadline,
        gate: &dyn AbilityCall,
    ) -> Result<ChangeTurnSource, ChangeStop> {
        match self {
            Self::Helper(turns) => turns
                .take(deadline, gate)
                .await
                .map(ChangeTurnSource::Helper),
            #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
            Self::Notes(turns) => turns
                .take(deadline, gate)
                .await
                .map(ChangeTurnSource::Notes),
        }
    }

    pub(super) fn apply_frame(
        &self,
        request: ChangeRequest,
        expected: ExpectedResult,
        approved: &Inspection,
    ) -> Result<ApplyChange, FrameError> {
        let ChangeRequest {
            token,
            op,
            input,
            scope,
        } = request;
        match self {
            Self::Helper(_) => ApplyFrame::new(&PimChangeRequest::Apply {
                token,
                op,
                args: Box::new(ApplyArgs {
                    input,
                    expected,
                    approved: approved.clone(),
                }),
                scope: json!({token.info().scope_key: scope}),
            })
            .map(ApplyChange::Helper),
            #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
            Self::Notes(_) => Ok(ApplyChange::Notes(expected)),
        }
    }
}

impl ChangeTurnSource {
    pub(super) async fn open_session(
        self,
        gate: &dyn AbilityCall,
    ) -> Result<OpenChange, ChangeStop> {
        match self {
            Self::Helper(turn) => turn.open_session(gate).await.map(OpenChange::Helper),
            #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
            Self::Notes(turn) => Ok(OpenChange::Notes(turn.open_session())),
        }
    }
}

impl OpenChange {
    pub(super) async fn inspect(
        &mut self,
        request: &InspectChange,
        gate: &Arc<dyn AbilityCall>,
    ) -> Result<InspectReply, ChangeStop> {
        match (self, request) {
            (Self::Helper(session), InspectChange::Helper(frame)) => {
                session.inspect(frame, gate.as_ref()).await
            }
            #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
            (Self::Notes(session), InspectChange::Notes(request)) => {
                session.inspect(request.clone(), gate.clone()).await
            }
            #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
            _ => Err(ChangeStop::SourceRefused("internal_error")),
        }
    }

    pub(super) async fn apply<H: Handoff, E>(
        self,
        request: ApplyChange,
        commit: impl Future<Output = Result<H, E>> + Send,
    ) -> Result<ApplyOutcome, NotSent<E>> {
        match (self, request) {
            (Self::Helper(session), ApplyChange::Helper(frame)) => {
                session.apply(frame, commit).await
            }
            #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
            (Self::Notes(session), ApplyChange::Notes(expected)) => {
                session.apply(expected, commit).await
            }
            #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
            _ => Err(NotSent::Stopped(ChangeStop::SourceRefused(
                "internal_error",
            ))),
        }
    }
}
