use std::sync::Arc;

pub(crate) use super::super::inner::AdmissionRefusal;
use super::super::inner::{self, Host, Kind, Request};
use super::super::SeamResult;
use crate::{
    ability_grants::InvocationGuard, computer_grants::ExpectedApp, AcceptedBindFacts,
    RouteIdentity, Value,
};

#[derive(Debug)]
pub(crate) struct AdmittedBlock(inner::AdmittedBlock);

impl AdmittedBlock {
    pub(crate) fn admit(
        host: &Host,
        facts: &AcceptedBindFacts,
        kind: Kind,
        arguments: &Value,
    ) -> Result<Self, AdmissionRefusal> {
        inner::AdmittedBlock::admit(host, facts, kind, arguments).map(Self)
    }

    pub(crate) async fn dispatch_for_test(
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

pub(crate) struct TestReply {
    pub(crate) result: SeamResult,
    pub(crate) identity: RouteIdentity,
}

#[derive(Default)]
pub(crate) struct InvocationMarks(inner::InvocationMarks);

impl InvocationMarks {
    pub(crate) fn delivered(
        &mut self,
        host: &Host,
        identity: &RouteIdentity,
        plane: crate::private_content::ReplyPlane,
        delivered: &Value,
    ) {
        self.0.delivered(host, identity, plane, delivered);
    }

    pub(crate) async fn finish<T>(
        self,
        host: &Host,
        outer_facts: &AcceptedBindFacts,
        result: T,
    ) -> T {
        self.0.finish(host, outer_facts, result).await
    }
}
