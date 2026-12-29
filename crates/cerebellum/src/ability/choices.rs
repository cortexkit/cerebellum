//! Read choices from the module's actual personal-store routes.

use std::sync::Arc;

use cerebellum_ability::{page::ScopeChoice, Platform, Token};
use cerebellum_core::{activity::ActivityLog, identity::AcceptedBindFacts};

use crate::{
    ability_grants::{
        card_picks::{ChoiceReads, PickError, PickRequest},
        turn_on::FreshChoices,
    },
    cingulate_client::route::BoxFuture,
};

use super::{call::AbilityCall, AbilityPlane};

#[derive(Clone, Copy)]
pub(crate) struct PickSource<'a> {
    pub(crate) plane: &'a AbilityPlane,
    pub(crate) activity: &'a ActivityLog,
}

impl<'a> PickSource<'a> {
    pub(crate) fn for_call(
        self,
        facts: &'a AcceptedBindFacts,
        gate: Arc<dyn AbilityCall>,
    ) -> CallChoices<'a> {
        CallChoices {
            source: self,
            facts,
            gate,
        }
    }
}

/// A refresh after the person answers can read choices but cannot run setup.
#[derive(Clone)]
pub(crate) struct CallChoices<'a> {
    source: PickSource<'a>,
    facts: &'a AcceptedBindFacts,
    gate: Arc<dyn AbilityCall>,
}

impl CallChoices<'_> {
    async fn read(
        &self,
        token: Token,
        request: PickRequest,
        saved: Option<Vec<String>>,
    ) -> Result<Vec<ScopeChoice>, PickError> {
        if self.gate.stopped() {
            return Err(PickError::Stopped);
        }
        let PickSource { plane, activity } = self.source;
        let result = if let Some(saved) = saved {
            plane
                .offer_choices(
                    activity,
                    self.facts,
                    self.gate.clone(),
                    token,
                    request,
                    saved,
                )
                .await
        } else {
            plane
                .card_choices(activity, self.facts, self.gate.clone(), token, request)
                .await
        };
        if self.gate.stopped() {
            return Err(PickError::Stopped);
        }
        result
    }
}

impl ChoiceReads for CallChoices<'_> {
    fn platform(&self) -> Platform {
        self.source.plane.platform
    }

    fn stopped(&self) -> bool {
        self.gate.stopped()
    }

    fn read_choices(
        &self,
        token: Token,
        request: PickRequest,
        saved: Vec<String>,
    ) -> BoxFuture<'_, Result<Vec<ScopeChoice>, PickError>> {
        Box::pin(self.read(
            token,
            request,
            (request != PickRequest::AttendedCall).then_some(saved),
        ))
    }
}

impl FreshChoices for CallChoices<'_> {
    fn list(&self, token: Token) -> BoxFuture<'_, Result<Vec<ScopeChoice>, PickError>> {
        Box::pin(self.read(token, PickRequest::Grant, None))
    }
}
