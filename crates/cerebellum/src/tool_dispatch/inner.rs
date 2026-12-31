//! Host admission and dispatch for the nested calls an ability can make.

use std::sync::Arc;

use super::plane::{PlaneCall, PlaneDispatch, SeamOutcome};
use super::{admitted_capability, session_flow_refusal};
use crate::ability_runtime::inner::{Host, Kind, Request};
use crate::{AcceptedBindFacts, Planes};

fn admit(planes: &Planes, facts: &AcceptedBindFacts, kind: Kind) -> Result<(), SeamOutcome> {
    let name = kind.tool();
    let route_error = SeamOutcome::RouteError;
    if admitted_capability(name, planes, planes.browser_dispatch_admitted()).is_none() {
        return Err(route_error(
            cortexkit_role_tool_provider::errors::tool_disabled(name),
        ));
    }
    if let Some(value) = session_flow_refusal(facts) {
        return Err(SeamOutcome::Reply { value, plane: None });
    }
    if !facts.admits_session_calls() {
        return Err(route_error(crate::session_caller_error(facts)));
    }
    crate::tool_provider::check_tool_call(
        &serde_json::Map::from_iter([("name".into(), name.into())]),
        planes,
    )
    .map_err(route_error)
}

pub(crate) fn host(planes: &Planes) -> Host {
    let shared = Arc::new(planes.clone());
    let admission = shared.clone();
    let dispatch = shared.clone();
    let classify = shared.clone();
    #[cfg(windows)]
    let windows_refusals = planes.enforce_windows_browser_refusals();
    #[cfg(ability_package_host_reviewed)]
    let launch = shared.clone();
    Host {
        admit: Arc::new(move |facts, kind| admit(&admission, facts, kind)),
        translate: Arc::new(|kind, arguments| match kind {
            #[cfg(ability_package_host_reviewed)]
            Kind::Computer => crate::flat_tools::translate_computer(arguments),
            Kind::OwnBrowser => crate::flat_tools::translate_browser(arguments),
        }),
        track_invocation: Arc::new(crate::grant_enforcement::track_invocation),
        dispatch: Arc::new(move |request: Request<'_>, block, guard, expected_app| {
            let planes = dispatch.clone();
            Box::pin(async move {
                PlaneCall {
                    conversation_key: request.conversation_key,
                    inner: Some(super::plane::InnerChecks {
                        guard,
                        expected_app,
                    }),
                    ..PlaneCall::direct(
                        &planes,
                        request.facts,
                        request.address,
                        request.observation,
                    )
                }
                .dispatch(PlaneDispatch::Flat(block.translated()))
                .await
            })
        }),
        #[cfg(windows)]
        windows_refusal: Arc::new(move |kind, arguments| {
            windows_refusals
                .then(|| crate::windows_withheld::tool_dispatch_refusal(kind.tool(), arguments))
                .flatten()
                .map(|refusal| SeamOutcome::error(refusal.code, refusal.message))
        }),
        #[cfg(ability_package_host_reviewed)]
        launch: Arc::new(move |facts| {
            let planes = launch.clone();
            Box::pin(async move {
                super::handle_browser_control(
                    crate::browser_session::BROWSER_LAUNCH,
                    &serde_json::json!({}),
                    facts,
                    &planes,
                )
                .await
            })
        }),
        classify: Arc::new(move |identity, plane, value| {
            crate::private_content::classify_delivered(&classify, identity, plane, value)
        }),
        write_marks: Arc::new(move |facts, sources| {
            let planes = shared.clone();
            Box::pin(async move {
                crate::private_content::write_delivery_marks(&planes, facts, &sources).await;
            })
        }),
    }
}
