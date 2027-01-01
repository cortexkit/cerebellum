use std::sync::Arc;

pub use super::super::inner::AdmissionRefusal;
use super::super::inner::{self, Host, Kind, Request};
use super::super::SeamResult;
use crate::{
    ability_grants::InvocationGuard, computer_grants::ExpectedApp, AcceptedBindFacts, RouteIdentity,
};
use serde_json::Value;

#[derive(Debug)]
pub struct AdmittedBlock(inner::AdmittedBlock);

impl AdmittedBlock {
    pub fn admit(
        host: &Host,
        facts: &AcceptedBindFacts,
        kind: Kind,
        arguments: &Value,
    ) -> Result<Self, AdmissionRefusal> {
        inner::AdmittedBlock::admit(host, facts, kind, arguments).map(Self)
    }

    pub async fn dispatch_for_test(
        &self,
        host: &Host,
        request: Request<'_>,
        guard: &Arc<InvocationGuard>,
        expected_app: Option<ExpectedApp>,
    ) -> TestReply {
        let reply = self.0.dispatch(host, request, guard, expected_app).await;
        TestReply {
            result: reply.result,
            identity: reply.identity,
        }
    }
}

pub struct TestReply {
    pub result: SeamResult,
    pub identity: RouteIdentity,
}

#[derive(Default)]
pub struct InvocationMarks(inner::InvocationMarks);

impl InvocationMarks {
    pub fn delivered(
        &mut self,
        host: &Host,
        identity: &RouteIdentity,
        plane: cerebellum_core::private_content::ReplyPlane,
        delivered: &Value,
    ) {
        self.0.delivered(host, identity, plane, delivered);
    }

    pub async fn finish<T>(self, host: &Host, outer_facts: &AcceptedBindFacts, result: T) -> T {
        self.0.finish(host, outer_facts, result).await
    }
}
