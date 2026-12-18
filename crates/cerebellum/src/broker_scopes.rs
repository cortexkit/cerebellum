//! Model Runner names sessions. Only the supervisor can say which ones are
//! current and whether one is the linked parent of another.

use crate::scope_watch::{broker_wall_clock_ms, BrokerScopeFailure, ScopeKey, ScopeRevocation};
use serde_json::{Map, Value};
use subc_protocol::scope::{ParentState, ScopeKind, ScopeParent, ScopeStamp};
use subc_protocol::Principal;
use tokio::time::Instant;

type Invalid = (String, &'static str);

fn tuple(value: &Value, name: &str) -> Result<ScopeKey, Invalid> {
    let fields = value
        .as_object()
        .ok_or_else(|| (name.into(), "wrong_type"))?;
    for field in fields.keys() {
        if !matches!(field.as_str(), "owner" | "ref" | "scope_epoch") {
            return Err((format!("{name}.{field}"), "unknown_field"));
        }
    }
    for field in ["owner", "ref", "scope_epoch"] {
        if !fields.contains_key(field) {
            return Err((format!("{name}.{field}"), "missing_field"));
        }
    }
    match fields["ref"].as_str() {
        None => return Err((format!("{name}.ref"), "wrong_type")),
        Some("") => return Err((format!("{name}.ref"), "empty_value")),
        Some(_) => {}
    }
    if fields["scope_epoch"].as_u64().is_none() {
        return Err((format!("{name}.scope_epoch"), "wrong_type"));
    }
    let stamp: ScopeParent = serde_json::from_value(value.clone())
        .map_err(|_| (format!("{name}.owner"), "invalid_value"))?;
    // A management caller cannot invent a scope authority or extend a
    // principal with fields an older protocol reader might ignore.
    if !matches!(&stamp.owner, Principal::Reserved {module_id} if !module_id.is_empty())
        || serde_json::to_value(&stamp.owner).ok().as_ref() != Some(&fields["owner"])
    {
        return Err((format!("{name}.owner"), "invalid_value"));
    }
    Ok(ScopeKey {
        owner: stamp.owner,
        scope_ref: stamp.scope_ref,
        scope_epoch: stamp.scope_epoch,
    })
}

#[derive(Debug)]
pub(crate) struct Requested {
    pub(crate) scope: ScopeKey,
    pub(crate) parent: Option<ScopeKey>,
}

impl Requested {
    pub(crate) fn query(request: &Map<String, Value>) -> Result<Self, Invalid> {
        Self::parse(request, false).map(|(scope, _)| scope)
    }

    pub(crate) fn image(request: &Map<String, Value>) -> Result<(Self, &str), Invalid> {
        let (scopes, params) = Self::parse(request, true)?;
        match params.get("handle") {
            None => Err(("handle".into(), "missing_field")),
            Some(Value::String(s)) if s.is_empty() => Err(("handle".into(), "empty_value")),
            Some(Value::String(s)) => Ok((scopes, s)),
            Some(_) => Err(("handle".into(), "wrong_type")),
        }
    }

    fn parse(
        request: &Map<String, Value>,
        image: bool,
    ) -> Result<(Self, &Map<String, Value>), Invalid> {
        let params = request
            .get("params")
            .and_then(Value::as_object)
            .ok_or_else(|| ("params".into(), "wrong_type"))?;
        for field in params.keys() {
            if !(matches!(field.as_str(), "scope" | "parent_scope") || image && field == "handle") {
                return Err((field.clone(), "unknown_field"));
            }
        }
        let scope = tuple(
            params
                .get("scope")
                .ok_or_else(|| ("scope".into(), "missing_field"))?,
            "scope",
        )?;
        let parent = params
            .get("parent_scope")
            .map(|v| tuple(v, "parent_scope"))
            .transpose()?;
        Ok((Self { scope, parent }, params))
    }

    fn keys(&self) -> impl Iterator<Item = &ScopeKey> {
        std::iter::once(&self.scope).chain(self.parent.as_ref())
    }

    /// Fetch the child first. Never look up an arbitrary parent supplied by
    /// the broker: the child's own live stamp must name that exact head.
    pub(crate) async fn verify<'a>(
        &'a self,
        scopes: &'a ScopeRevocation,
        end: Option<Instant>,
    ) -> Result<Verified<'a>, BrokerScopeFailure> {
        use BrokerScopeFailure::{NotVerified, ResyncDeadline};

        // One absolute end for both lookups and the final read, so waiting
        // for an owner to sync never stretches the whole check past the
        // resync limit, with or without an inbound deadline.
        let limit = Instant::now() + crate::scope_watch::BROKER_RESYNC_WAIT_LIMIT;
        let end = Some(end.map_or(limit, |end| end.min(limit)));
        scopes
            .with_current_capture_epochs(self.keys(), || ())
            .ok_or(NotVerified)?;
        // A resync timeout is uncertain only if neither epoch has been
        // retired and any already-read child has not expired.
        let failure = |error, child_expiry: Option<u64>| {
            if error != ResyncDeadline {
                return error;
            }
            scopes
                .with_current_capture_epochs(self.keys(), || {
                    if child_expiry.is_some_and(|at| at <= broker_wall_clock_ms()) {
                        NotVerified
                    } else {
                        ResyncDeadline
                    }
                })
                .unwrap_or(NotVerified)
        };
        let child = scopes
            .describe_broker_scope(&self.scope, end)
            .await
            .map_err(|error| failure(error, None))?;
        let parent = match (&self.parent, &child.parent, child.parent_state) {
            (None, None, None) if child.attributes.run_id.is_none() => None,
            // A flow can be linked for attribution, but it never borrows a
            // parent's pictures or privacy flags. Only its own tuple is read.
            (None, Some(_), Some(ParentState::Linked))
                if child.attributes.flow_id.is_some() && child.attributes.run_id.is_none() =>
            {
                None
            }
            (Some(key), Some(link), Some(ParentState::Linked))
                if child.kind != ScopeKind::Head
                    && child.attributes.flow_id.is_none()
                    && key.owner == link.owner
                    && key.scope_ref == link.scope_ref
                    && key.scope_epoch == link.scope_epoch
                    && key.owner == child.owner
                    && key.scope_ref != child.scope_ref =>
            {
                // A valid link is not proof that the two sessions belong to
                // the same agent. Without a child ID, no head can match.
                let agent = child
                    .attributes
                    .agent_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or(NotVerified)?;
                let head = scopes
                    .describe_broker_scope(key, end)
                    .await
                    .map_err(|error| failure(error, child.expires_at_ms))?;
                if head.kind != ScopeKind::Head
                    || head.parent.is_some()
                    || head.parent_state.is_some()
                    || head.attributes.flow_id.is_some()
                    || head.attributes.run_id.is_some()
                    || head.attributes.agent_id.as_deref() != Some(agent)
                {
                    return Err(NotVerified);
                }
                Some(head)
            }
            _ => return Err(NotVerified),
        };
        Ok(Verified {
            request: self,
            scopes,
            end,
            child,
            parent,
        })
    }
}

pub(crate) struct Verified<'a> {
    request: &'a Requested,
    scopes: &'a ScopeRevocation,
    end: Option<Instant>,
    child: ScopeStamp,
    parent: Option<ScopeStamp>,
}

impl Verified<'_> {
    pub(crate) fn agent_id(&self) -> Option<&str> {
        self.child.attributes.agent_id.as_deref()
    }

    pub(crate) fn stamps(&self) -> impl Iterator<Item = &ScopeStamp> {
        std::iter::once(&self.child).chain(self.parent.as_ref())
    }

    /// A scope may end while the other lookup, or the move check, is in flight.
    /// Keep the final synchronous read inside the local epoch fence.
    pub(crate) fn read<T>(&self, read: impl FnOnce() -> T) -> Option<T> {
        self.scopes
            .with_current_capture_epochs(self.request.keys(), || {
                let now = broker_wall_clock_ms();
                if self.end.is_some_and(|end| Instant::now() >= end)
                    || self
                        .stamps()
                        .any(|stamp| stamp.expires_at_ms.is_some_and(|at| at <= now))
                {
                    return None;
                }
                Some(read())
            })?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope_watch::ControlAnswer;
    use serde_json::json;
    use subc_protocol::scope::ScopeAttributes;

    fn identity() -> Value {
        json!({"owner": {"kind":"reserved", "module_id":"prefrontal"}, "ref":"r", "scope_epoch":0})
    }

    #[test]
    fn both_methods_require_complete_unambiguous_session_names() {
        for field in ["scope", "parent_scope"] {
            for (name, reason, value) in [
                (
                    "owner",
                    "missing_field",
                    json!({"ref":"r", "scope_epoch":1}),
                ),
                (
                    "owner",
                    "invalid_value",
                    json!({"owner":{"kind":"reserved","module_id":"prefrontal","extra":1},"ref":"r","scope_epoch":1}),
                ),
                (
                    "ref",
                    "empty_value",
                    json!({"owner":identity()["owner"], "ref":"", "scope_epoch":1}),
                ),
                (
                    "scope_epoch",
                    "wrong_type",
                    json!({"owner":identity()["owner"], "ref":"r", "scope_epoch":-1}),
                ),
                (
                    "epoch",
                    "unknown_field",
                    json!({"owner":identity()["owner"], "ref":"r", "epoch":1}),
                ),
            ] {
                let mut request = json!({"params":{"scope":identity()}});
                request["params"][field] = value;
                let expected = (format!("{field}.{name}"), reason);
                assert_eq!(
                    Requested::query(request.as_object().unwrap()).unwrap_err(),
                    expected
                );
                request["params"]["handle"] = json!("ih123");
                assert_eq!(
                    Requested::image(request.as_object().unwrap()).unwrap_err(),
                    expected
                );
            }
        }
    }

    #[tokio::test]
    async fn an_absent_session_does_not_retire_a_future_bind_at_epoch_zero() {
        let scopes = ScopeRevocation::default();
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        assert!(scopes.control.connect(&tx));
        let params = json!({"params":{"scope":identity()}});
        let request = Requested::query(params.as_object().unwrap()).unwrap();
        let stamp = ScopeStamp::new(request.scope.owner.clone(), "r", 0, ScopeKind::Head)
            .with_owner_authorized(true);
        for live in [false, true] {
            if live {
                scopes.note_capture_epoch(&stamp);
            }
            let reply = async {
                let frame = tokio::time::timeout(crate::test_support::HANG_GUARD, rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                let mut response = json!({"op":"scope.describe", "status":"not_live",
                    "owner_synced":true, "owner_configured":true,"daemon_incarnation":"fixture"});
                if live {
                    response["status"] = json!("live");
                    response["scope_epoch"] = json!(0);
                    response["scope"] = json!(stamp);
                }
                assert!(scopes
                    .control
                    .deliver(frame.header.corr, ControlAnswer::Response(response)));
            };
            let (proof, ()) = tokio::join!(request.verify(&scopes, None), reply);
            assert_eq!(
                proof.as_ref().map(|_| ()),
                if live {
                    Ok(())
                } else {
                    Err(&BrokerScopeFailure::NotVerified)
                }
            );
            if let Ok(proof) = proof {
                assert_eq!(proof.read(|| 1), Some(1));
                scopes.record_capture_end(&request.scope);
                assert_eq!(proof.read(|| 2), None);
            }
        }
    }

    /// The child and its head share one absolute end: a head whose owner has
    /// not synced gets only what the child's lookup left of it, even when
    /// some of the head's probes fail.
    #[tokio::test(start_paused = true)]
    async fn a_child_and_its_head_share_one_end() {
        use std::time::Duration;
        let owner = Principal::Reserved {
            module_id: "prefrontal".into(),
        };
        let head =
            ScopeStamp::new(owner.clone(), "head", 0, ScopeKind::Head).with_owner_authorized(true);
        let child = ScopeStamp::new(owner.clone(), "child", 2, ScopeKind::Worker)
            .with_owner_authorized(true)
            .with_attributes(ScopeAttributes::new().with_agent_id(Some("fixture-agent".into())))
            .with_parent(Some(ScopeParent::new(owner.clone(), "head", 0)))
            .with_parent_state(Some(ParentState::Linked));
        let request = Requested {
            scope: ScopeKey::from_stamp(&child),
            parent: Some(ScopeKey::from_stamp(&head)),
        };
        let unsynced = json!({"op":"scope.describe", "status":"not_live",
            "owner_synced":false, "owner_configured":true, "daemon_incarnation":"fixture"});
        let live = json!({"op":"scope.describe", "status":"live", "scope_epoch":2,
            "owner_synced":true, "owner_configured":true, "daemon_incarnation":"fixture",
            "scope":child});
        let ms = Duration::from_millis;
        // (caller's deadline, when the child's owner syncs, the head's last
        // question, when the check returns), all from the check's start.
        for (deadline, child_syncs_at, last_head_question, returned) in [
            (Some(ms(900)), ms(100), ms(850), ms(900)),
            (None, ms(29_500), ms(44_950), ms(45_000)),
        ] {
            let scopes = ScopeRevocation::default();
            let (tx, mut rx) = tokio::sync::mpsc::channel(4);
            assert!(scopes.control.connect(&tx));
            let start = Instant::now();
            let verify = request.verify(&scopes, deadline.map(|after| start + after));
            tokio::pin!(verify);
            let mut head_questions = Vec::new();
            let result = loop {
                tokio::select! {
                    result = &mut verify => break result,
                    Some(frame) = rx.recv() => {
                        let body: Value = serde_json::from_slice(&frame.body).unwrap();
                        let at = start.elapsed();
                        let reply = if body["ref"] == "head" {
                            head_questions.push(at);
                            if head_questions.len() == 2 || at == last_head_question {
                                ControlAnswer::Error(json!({"code":"unavailable","message":"try again"}))
                            } else {
                                ControlAnswer::Response(unsynced.clone())
                            }
                        } else {
                            assert_eq!(body["ref"], "child");
                            ControlAnswer::Response(if at >= child_syncs_at { live.clone() } else { unsynced.clone() })
                        };
                        assert!(scopes.control.deliver(frame.header.corr, reply));
                    }
                }
            };
            assert_eq!(result.map(|_| ()), Err(BrokerScopeFailure::ResyncDeadline));
            assert_eq!(head_questions.first(), Some(&child_syncs_at));
            assert_eq!(head_questions.last(), Some(&last_head_question));
            assert_eq!(start.elapsed(), returned, "{deadline:?}");
            assert!(rx.try_recv().is_err(), "a probe outlived the shared end");
            assert_eq!(scopes.control.outstanding(), 0);
        }
    }
}
