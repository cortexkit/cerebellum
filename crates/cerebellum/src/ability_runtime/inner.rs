use std::collections::BTreeSet;
use std::sync::Arc;

use super::{SeamOutcome, SeamResult};
use crate::ability_grants::InvocationGuard;
use crate::computer_grants::ExpectedApp;
use crate::{AcceptedBindFacts, RouteIdentity, Value};
use cerebellum_browser::browser_tool_schema::BROWSER_USE;
use cerebellum_core::flat_dispatch::InvalidFlatRequest;
use cerebellum_core::private_content::{ReplyPlane, Source};

type Future<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;
pub(crate) type FlatDispatch =
    cerebellum_core::flat_dispatch::FlatDispatch<cerebellum_browser::browser::keys::Key>;
type Admission = dyn Fn(&AcceptedBindFacts, Kind) -> Result<(), SeamOutcome> + Send + Sync;
type Translate = dyn Fn(Kind, &Value) -> Result<FlatDispatch, InvalidFlatRequest> + Send + Sync;
#[cfg(windows)]
type WindowsRefusal = dyn Fn(Kind, &Value) -> Option<SeamOutcome> + Send + Sync;
type TrackInvocation = dyn Fn(&Arc<InvocationGuard>) + Send + Sync;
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
    pub(crate) observation: &'a cerebellum_core::call::CallObservation,
}

#[derive(Clone)]
pub(crate) struct Host {
    pub(crate) admit: Arc<Admission>,
    pub(crate) translate: Arc<Translate>,
    pub(crate) track_invocation: Arc<TrackInvocation>,
    pub(crate) dispatch: Arc<Dispatch>,
    #[cfg(windows)]
    pub(crate) windows_refusal: Arc<WindowsRefusal>,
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
            Self::Computer => cerebellum_core::reply_notes::COMPUTER_USE,
            Self::OwnBrowser => BROWSER_USE,
        }
    }
}

#[derive(Debug)]
pub(crate) enum AdmissionRefusal {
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
        if let Some(refusal) = (host.windows_refusal)(kind, arguments) {
            return Err(AdmissionRefusal::Seam(refusal));
        }
        let dispatch = (host.translate)(kind, arguments).map_err(AdmissionRefusal::Invalid)?;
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
        (host.track_invocation)(guard);
        let mut result = (host.dispatch)(call, self, guard, expected_app).await;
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
pub(crate) struct InvocationMarks(BTreeSet<Source>);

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

#[cfg(test)]
mod tests {
    use super::strip_host_fields;
    use serde_json::json;

    #[test]
    fn inner_replies_strip_host_fields_at_every_level() {
        let mut reply = json!({
            "outcome": "ok",
            "image": {"data_b64": "inline"},
            "image_handle": "handle",
            "browser_session_id": "host-only",
            "read_page": {"state_text": "page", "image": "nested"},
            "steps": [{"image_handle": "nested", "browser_session_id": "host-only", "value": "text"}],
        });
        strip_host_fields(&mut reply);
        assert_eq!(
            reply,
            json!({
                "outcome": "ok",
                "read_page": {"state_text": "page"},
                "steps": [{"value": "text"}],
            })
        );
    }
}
