use std::collections::BTreeSet;
use std::sync::Arc;

use super::plane::SeamResult;
use super::SeamOutcome;
use crate::ability_grants::InvocationGuard;
use crate::computer_grants::ExpectedApp;
use crate::flat_tools;
use crate::{AcceptedBindFacts, RouteIdentity, Value};
use cerebellum_core::flat_dispatch::InvalidFlatRequest;
use cerebellum_core::private_content::{ReplyPlane, Source};

type Future<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;
pub(crate) type FlatDispatch =
    cerebellum_core::flat_dispatch::FlatDispatch<cerebellum_browser::browser::keys::Key>;
type Admission = dyn Fn(&AcceptedBindFacts, Kind) -> Result<(), SeamOutcome> + Send + Sync;
type Dispatch = dyn for<'a> Fn(
        Request<'a>,
        &'a AdmittedBlock,
        &'a Arc<InvocationGuard>,
        Option<ExpectedApp>,
    ) -> Future<'a, SeamResult>
    + Send
    + Sync;
#[cfg(ability_package_host_reviewed)]
type Launch = dyn for<'a> Fn(&'a AcceptedBindFacts) -> Future<'a, Value> + Send + Sync;
type Classify = dyn Fn(&RouteIdentity, ReplyPlane, &Value) -> Option<Source> + Send + Sync;
type WriteMarks =
    dyn for<'a> Fn(&'a AcceptedBindFacts, Vec<Source>) -> Future<'a, ()> + Send + Sync;

#[derive(Clone, Copy)]
pub(crate) struct Request<'a> {
    pub(crate) facts: &'a AcceptedBindFacts,
    pub(crate) address: (u16, u32, u64),
    pub(crate) conversation_key: &'a str,
    pub(crate) observation: &'a crate::tool_dispatch::CallObservation,
}

#[derive(Clone)]
pub(crate) struct Host {
    pub(crate) admit: Arc<Admission>,
    pub(crate) dispatch: Arc<Dispatch>,
    #[cfg(windows)]
    pub(crate) windows_refusals: bool,
    #[cfg(ability_package_host_reviewed)]
    pub(crate) launch: Arc<Launch>,
    pub(crate) classify: Arc<Classify>,
    pub(crate) write_marks: Arc<WriteMarks>,
}

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    #[cfg(ability_package_host_reviewed)]
    Computer,
    OwnBrowser,
}

impl Kind {
    pub(crate) fn tool(self) -> &'static str {
        match self {
            #[cfg(ability_package_host_reviewed)]
            Self::Computer => flat_tools::COMPUTER_USE,
            Self::OwnBrowser => flat_tools::BROWSER_USE,
        }
    }
}

#[derive(Debug)]
pub(super) enum AdmissionRefusal {
    Invalid(InvalidFlatRequest),
    ActionNotAllowed,
    Seam(SeamOutcome),
}

#[derive(Debug)]
pub(crate) struct AdmittedBlock(FlatDispatch);

impl AdmittedBlock {
    /// There is no inner route envelope or schema pin. The flat tool must
    /// still be admitted, including by the host's current catalog.
    pub(super) fn admit(
        host: &Host,
        facts: &AcceptedBindFacts,
        kind: Kind,
        arguments: &Value,
    ) -> Result<Self, AdmissionRefusal> {
        (host.admit)(facts, kind).map_err(AdmissionRefusal::Seam)?;
        // The outer ability grant, not the route's flat-tool scope, admits
        // individual actions. All remaining refusals still use the flat name.
        #[cfg(windows)]
        if let Some(refusal) = host
            .windows_refusals
            .then(|| crate::windows_withheld::tool_dispatch_refusal(kind.tool(), arguments))
            .flatten()
        {
            return Err(AdmissionRefusal::Seam(SeamOutcome::error(
                refusal.code,
                refusal.message,
            )));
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

    pub(crate) fn translated(&self) -> &FlatDispatch {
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
        host: &Host,
        call: Request<'_>,
        guard: &Arc<InvocationGuard>,
        expected_app: Option<ExpectedApp>,
    ) -> InnerReply {
        let identity = call.facts.identity.clone();
        crate::grant_enforcement::track_invocation(guard);
        let mut result = (host.dispatch)(call, self, guard, expected_app).await;
        if let SeamOutcome::Reply { value, .. } = &mut result.outcome {
            strip_host_fields(value);
        }
        InnerReply { result, identity }
    }

    #[cfg(test)]
    pub(super) async fn dispatch_for_test(
        &self,
        call: super::PlaneCall<'_>,
        guard: &Arc<InvocationGuard>,
        expected_app: Option<ExpectedApp>,
    ) -> InnerReply {
        let host = crate::tool_dispatch::inner::host(call.planes);
        let request = Request {
            facts: call.facts,
            address: call.request,
            conversation_key: call.conversation_key,
            observation: call.observation,
        };
        self.dispatch(&host, request, guard, expected_app).await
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
        host: &Host,
        identity: &RouteIdentity,
        plane: ReplyPlane,
        delivered: &Value,
    ) {
        self.0.extend((host.classify)(identity, plane, delivered));
    }

    /// Consume the accumulator once, on both successful and failed invocation
    /// endings. Deliveries are attributed to the outer route, not a derived
    /// browser context.
    pub(super) async fn finish<T>(
        self,
        host: &Host,
        outer_facts: &AcceptedBindFacts,
        result: T,
    ) -> T {
        (host.write_marks)(outer_facts, self.0.into_iter().collect()).await;
        result
    }
}
