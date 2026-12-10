use std::{collections::BTreeSet, sync::Arc};

use super::plane::{InnerChecks, SeamResult};
use super::{PlaneCall, PlaneDispatch, SeamOutcome};
use crate::ability_grants::InvocationGuard;
use crate::computer_grants::ExpectedApp;
use crate::flat_tools::{self, FlatDispatch, InvalidFlatRequest};
use crate::private_content::{self, ReplyPlane, Source};
use crate::{tool_dispatch, tool_provider, AcceptedBindFacts, Planes, RouteIdentity, Value};

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Computer,
    OwnBrowser,
}

#[derive(Debug)]
pub(super) enum AdmissionRefusal {
    Invalid(InvalidFlatRequest),
    ActionNotAllowed,
    Seam(SeamOutcome),
}

#[derive(Debug)]
pub(super) struct AdmittedBlock(FlatDispatch);

impl AdmittedBlock {
    /// There is no inner route envelope or schema pin. The flat tool must
    /// still be admitted, including by the host's current catalog.
    pub(super) fn admit(
        planes: &Planes,
        facts: &AcceptedBindFacts,
        kind: Kind,
        arguments: &Value,
    ) -> Result<Self, AdmissionRefusal> {
        let name = match kind {
            Kind::Computer => flat_tools::COMPUTER_USE,
            Kind::OwnBrowser => flat_tools::BROWSER_USE,
        };
        let route_error = |error| AdmissionRefusal::Seam(SeamOutcome::RouteError(error));
        if tool_dispatch::admitted_capability(name, planes, planes.browser_dispatch_admitted())
            .is_none()
        {
            return Err(route_error(
                cortexkit_role_tool_provider::errors::tool_disabled(name),
            ));
        }
        if let Some(value) = tool_dispatch::session_flow_refusal(facts) {
            return Err(AdmissionRefusal::Seam(SeamOutcome::Reply {
                value,
                plane: None,
            }));
        }
        if !facts.admits_session_calls() {
            return Err(route_error(crate::session_caller_error(facts)));
        }
        tool_provider::check_tool_call(
            &serde_json::Map::from_iter([("name".into(), name.into())]),
            planes,
        )
        .map_err(route_error)?;
        // The outer ability grant, not the route's flat-tool scope, admits
        // individual actions. All remaining refusals still use the flat name.
        if let Some((code, message)) = tool_dispatch::windows_tool_refusal(planes, name, arguments)
        {
            return Err(AdmissionRefusal::Seam(SeamOutcome::error(code, message)));
        }
        let dispatch = match kind {
            Kind::Computer => flat_tools::translate_computer(arguments),
            Kind::OwnBrowser => flat_tools::translate_browser(arguments),
        }
        .map_err(AdmissionRefusal::Invalid)?;
        match dispatch {
            FlatDispatch::UserBrowser { .. } | FlatDispatch::Management { .. } => {
                Err(AdmissionRefusal::ActionNotAllowed)
            }
            _ => Ok(Self(dispatch)),
        }
    }

    pub(super) fn translated(&self) -> &FlatDispatch {
        &self.0
    }

    #[cfg(feature = "test-support")]
    pub(super) fn translated_mut(&mut self) -> &mut FlatDispatch {
        &mut self.0
    }

    /// The caller has checked this action and its reach, and is running under
    /// the outer call's grant and terminal scopes. The optional browser key
    /// names the invocation's own browser context, never the outer browser.
    pub(super) async fn dispatch(
        &self,
        call: PlaneCall<'_>,
        guard: &Arc<InvocationGuard>,
        browser_key: &str,
        expected_app: Option<ExpectedApp>,
    ) -> InnerReply {
        let mut facts = call.facts.clone();
        if matches!(
            self.0,
            FlatDispatch::Browser { .. } | FlatDispatch::BrowserKey { .. }
        ) {
            facts.identity.conversation_key = browser_key.to_owned();
        }
        facts.identity.witness = facts.identity.witness.linked();
        // Keep the bound route's conversation for liveness, even when the
        // plane uses a derived key for the session, grants and profile.
        let call = PlaneCall {
            facts: &facts,
            inner: Some(InnerChecks {
                guard,
                expected_app,
            }),
            ..call
        };
        crate::grant_enforcement::track_invocation(guard);
        let mut result = call.dispatch(PlaneDispatch::Flat(&self.0)).await;
        if let SeamOutcome::Reply { value, .. } = &mut result.outcome {
            strip_images(value);
        }
        InnerReply {
            result,
            identity: facts.identity,
        }
    }
}

pub(super) struct InnerReply {
    pub(super) result: SeamResult,
    pub(super) identity: RouteIdentity,
}

pub(super) fn strip_images(value: &mut Value) {
    match value {
        Value::Object(object) => {
            object.remove("image");
            object.remove("image_handle");
            object.values_mut().for_each(strip_images);
        }
        Value::Array(values) => values.iter_mut().for_each(strip_images),
        _ => {}
    }
}

#[derive(Default)]
pub(super) struct InvocationMarks(BTreeSet<Source>);

impl InvocationMarks {
    /// Call only after a reply has been delivered. A reply withheld for reach
    /// or an ended guest did not expose data and must not contribute a mark.
    pub(super) fn delivered(
        &mut self,
        planes: &Planes,
        identity: &RouteIdentity,
        plane: ReplyPlane,
        delivered: &Value,
    ) {
        self.0.extend(private_content::classify_delivered(
            planes, identity, plane, delivered,
        ));
    }

    /// Consume the accumulator once, on both successful and failed invocation
    /// endings. Deliveries are attributed to the outer route, not a derived
    /// browser context.
    pub(super) async fn finish<T>(
        self,
        planes: &Planes,
        outer_facts: &AcceptedBindFacts,
        result: T,
    ) -> T {
        private_content::write_delivery_marks(
            planes,
            outer_facts,
            &self.0.into_iter().collect::<Vec<_>>(),
        )
        .await;
        result
    }
}
