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

pub(super) struct ChangeRequest {
    pub token: Token,
    pub op: String,
    pub input: Value,
    pub scope: BTreeSet<String>,
}

pub(crate) enum ChangeSource {
    Helper(Arc<ChangeTurns>),
}

pub(super) enum InspectChange {
    Helper(InspectFrame),
}

pub(super) enum ApplyChange {
    Helper(ApplyFrame),
}

pub(super) enum ChangeTurnSource {
    Helper(ChangeTurn),
}

pub(crate) enum OpenChange {
    Helper(ChangeSession),
}

impl ChangeSource {
    pub(super) fn inspect_frame(
        &self,
        request: ChangeRequest,
    ) -> Result<InspectChange, FrameError> {
        let ChangeRequest {
            token,
            op,
            input,
            scope,
        } = request;
        match self {
            Self::Helper(_) => InspectFrame::new(&PimChangeRequest::Inspect {
                token,
                op,
                args: input,
                scope: json!({token.info().scope_key: scope}),
            })
            .map(InspectChange::Helper),
        }
    }

    pub(super) async fn inspect(
        &self,
        request: &InspectChange,
        deadline: ChangeDeadline,
        gate: &dyn AbilityCall,
    ) -> Result<InspectReply, ChangeStop> {
        match (self, request) {
            (Self::Helper(turns), InspectChange::Helper(frame)) => {
                turns.inspect(frame, deadline, gate).await
            }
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
        }
    }
}

impl OpenChange {
    pub(super) async fn inspect(
        &mut self,
        request: &InspectChange,
        gate: &dyn AbilityCall,
    ) -> Result<InspectReply, ChangeStop> {
        match (self, request) {
            (Self::Helper(session), InspectChange::Helper(frame)) => {
                session.inspect(frame, gate).await
            }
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
        }
    }
}
