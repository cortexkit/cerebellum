use std::sync::{Mutex, MutexGuard, PoisonError};

use serde_json::{json, Map, Value};

use super::verify::{Diagnostic, Pin, VerifyError};

#[derive(Default)]
pub(super) struct PackageHealth(Mutex<Option<Refusal>>);

struct Refusal {
    package: String,
    version: String,
    reason: &'static str,
    unix_ms: u64,
    diagnostic: Diagnostic,
}

impl PackageHealth {
    fn lock(&self) -> MutexGuard<'_, Option<Refusal>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn record(&self, pin: &Pin, error: &VerifyError) {
        if let Some((reason, diagnostic)) = error.diagnostic() {
            let mut last = self.lock();
            *last = Some(Refusal {
                package: pin.name.clone(),
                version: pin.version.clone(),
                reason,
                unix_ms: crate::event_publish::unix_now_ms(),
                diagnostic,
            });
        }
    }

    pub(super) fn prefetched(&self, pins: &[Pin]) {
        let mut last = self.lock();
        if last
            .as_ref()
            .is_some_and(|last| pins.iter().any(|pin| pin.name == last.package))
        {
            *last = None;
        }
    }

    pub(super) fn add_metrics(&self, metrics: &mut Map<String, Value>) {
        if let Some(last) = self.lock().as_ref() {
            metrics.insert(
                "ability_install_last_package_refusal".into(),
                json!({
                    "package": last.package,
                    "version": last.version,
                    "reason": last.reason,
                    "unix_ms": last.unix_ms,
                    "rule": last.diagnostic.rule,
                    "offset": last.diagnostic.offset,
                    "member": last.diagnostic.member,
                }),
            );
        }
    }
}
