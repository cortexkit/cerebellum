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
    #[cfg(ability_package_host_reviewed)]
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
            #[cfg(ability_package_host_reviewed)]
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
            #[cfg(ability_package_host_reviewed)]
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

    #[cfg(ability_package_host_reviewed)]
    pub(super) fn translated(&self) -> &FlatDispatch {
        &self.0
    }

    #[cfg(ability_package_host_reviewed)]
    pub(super) fn translated_mut(&mut self) -> &mut FlatDispatch {
        &mut self.0
    }

    /// The caller has checked that the ability may perform the action on the
    /// requested app or site. A browser caller uses derived facts for its
    /// browser context, but checks whether the outer conversation is still
    /// bound because the invocation has no route of its own.
    pub(super) async fn dispatch(
        &self,
        call: PlaneCall<'_>,
        guard: &Arc<InvocationGuard>,
        expected_app: Option<ExpectedApp>,
    ) -> InnerReply {
        let identity = call.facts.identity.clone();
        let call = PlaneCall {
            inner: Some(InnerChecks {
                guard,
                expected_app,
            }),
            ..call
        };
        crate::grant_enforcement::track_invocation(guard);
        let mut result = call.dispatch(PlaneDispatch::Flat(&self.0)).await;
        if let SeamOutcome::Reply { value, .. } = &mut result.outcome {
            strip_host_fields(value);
        }
        InnerReply { result, identity }
    }
}

pub(super) struct InnerReply {
    pub(super) result: SeamResult,
    pub(super) identity: RouteIdentity,
}

pub(super) fn strip_host_fields(value: &mut Value) {
    match value {
        Value::Object(object) => {
            object.remove("image");
            object.remove("image_handle");
            object.remove("browser_session_id");
            object.values_mut().for_each(strip_host_fields);
        }
        Value::Array(values) => values.iter_mut().for_each(strip_host_fields),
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

    /// Record a store answer the guest received. Every successful answer from
    /// a personal store is private, even an empty one, so nothing in it needs
    /// inspecting.
    #[cfg(ability_package_host_reviewed)]
    pub(super) fn store_delivered(&mut self) {
        self.0.insert(Source::DesktopApp);
    }

    #[cfg(ability_package_host_reviewed)]
    pub(super) fn sources(&self) -> Vec<Source> {
        self.0.iter().copied().collect()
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
