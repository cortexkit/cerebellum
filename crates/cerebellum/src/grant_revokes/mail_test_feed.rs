use super::*;
use std::sync::{Arc, Mutex};

/// Deliver one revoke through the same apply, confirm and ack path as the bus.
#[cfg(app_commands_reviewed)]
pub(crate) async fn revoke(planes: &Planes, rule_id: &str) -> serde_json::Value {
    deliver(planes, rule_id)
        .await
        .expect("the revoke was confirmed")
}

/// The confirmation, or `None` when the feed left the revoke outstanding.
pub(crate) async fn deliver(planes: &Planes, rule_id: &str) -> Option<serde_json::Value> {
    let delivery = Message {
        body: serde_json::to_vec(&serde_json::json!({
            "revoke_id": "mail-fixture-revoke",
            "module": "cerebellum",
            "grant_id": rule_id,
            "requested_at_ms": 1,
        }))
        .unwrap(),
        confirmation: Arc::default(),
    };
    let mut reader = Feed {
        message: Some(delivery.clone()),
        confirmation: Arc::clone(&delivery.confirmation),
    };
    let applied = read_one(&mut reader, planes, &Gauges::default()).await;
    let mut result = delivery.confirmation.lock().unwrap();
    let confirmation = result.0.take();
    if applied.is_err() {
        assert!(confirmation.is_none(), "a failed revoke was confirmed");
        assert!(!result.1, "a failed revoke was acknowledged");
        return None;
    }
    assert!(result.1, "the feed was acknowledged after confirmation");
    confirmation
}

type Settlement = Arc<Mutex<(Option<serde_json::Value>, bool)>>;

struct Feed {
    message: Option<Message>,
    confirmation: Settlement,
}

impl Reader for Feed {
    fn empty(&mut self) -> BusFuture<'_, bool> {
        Box::pin(async { Ok(self.message.is_none()) })
    }

    fn next(&mut self) -> BusFuture<'_, Box<dyn Delivery>> {
        Box::pin(async { Ok(Box::new(self.message.take().unwrap()) as Box<dyn Delivery>) })
    }

    fn confirm<'a>(&'a mut self, confirmation: &'a Confirmation) -> BusFuture<'a, ()> {
        Box::pin(async move {
            self.confirmation.lock().unwrap().0 = Some(serde_json::to_value(confirmation).unwrap());
            Ok(())
        })
    }
}

#[derive(Clone)]
struct Message {
    body: Vec<u8>,
    confirmation: Settlement,
}

impl Delivery for Message {
    fn revoke(&self) -> Option<Revoke> {
        Revoke::decode(&self.body)
    }

    fn ack(&self) -> BusFuture<'_, ()> {
        Box::pin(async {
            let mut settled = self.confirmation.lock().unwrap();
            assert!(settled.0.is_some());
            settled.1 = true;
            Ok(())
        })
    }

    fn term(&self) -> BusFuture<'_, ()> {
        panic!("the synthetic feed message is valid")
    }
}
