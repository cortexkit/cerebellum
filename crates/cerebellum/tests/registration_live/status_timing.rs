//! Read only the fenced fixture's existing timings after the status round trip.

use std::{fs, path::Path, time::Duration};

use cerebellum::journal::call_records::{CallRecord, CallState, CALL_RECORD_FILE};
use cortexkit_role_tool_display::{DisplayKind, DisplayWrite};
use cortexkit_test_support::fenced_subc_env_dir;

use super::managed_settings::{record_phase, DIAGNOSTIC_PREFIX};

pub(super) const CALL_KEY: &str = "registration-live-status";

pub(super) struct RoundTrip {
    pub(super) catalog: Duration,
    pub(super) status: Duration,
    pub(super) through_write: Duration,
    pub(super) started_ms: u64,
    pub(super) replied_ms: u64,
}

impl RoundTrip {
    pub(super) fn report(&self, homes: &Path, launch: &str) {
        let data = fenced_subc_env_dir(homes, "XDG_DATA_HOME");
        let module = cerebellum_core::format_floor::module_directory(&data);
        let (begin, settle) = record_workers(&module).unwrap_or_default();
        let display = display_snapshot(&module);

        // The journal uses host wall time and records entry into each blocking
        // storage operation, not completion of its write or sync. Compare wall
        // time with the monotonic round trip before relating the two clocks.
        let wall_window = self.replied_ms.checked_sub(self.started_ms);
        let wall_consistent =
            wall_window.is_some_and(|ms| u128::from(ms).abs_diff(self.status.as_millis()) <= 5);
        let within_call = |at| {
            (wall_consistent && (self.started_ms..=self.replied_ms).contains(&at))
                .then(|| at - self.started_ms)
        };
        let pre_begin = begin.and_then(within_call);
        let begin_to_settle = pre_begin
            .zip(settle.and_then(within_call))
            .and_then(|(begin, settle)| settle.checked_sub(begin));
        let settle_to_reply = settle
            .and_then(within_call)
            .and_then(|offset| wall_window?.checked_sub(offset));

        // Display timing runs from arming on module ingress to just after the
        // writer flushes. The remainder is not a measurement of either wire leg.
        let module_queued = display.as_ref().map(|sample| sample.queued_ms);
        let module_active = display.as_ref().map(|sample| sample.active_ms);
        let outside_module = display.as_ref().and_then(|sample| {
            let module_ms = sample.queued_ms + sample.active_ms + sample.held_ms;
            self.status.as_millis().checked_sub(u128::from(module_ms))
        });
        let display_store_from_reply = display
            .as_ref()
            .filter(|_| wall_consistent)
            .map(|sample| i128::from(sample.store_ms) - i128::from(self.replied_ms));
        record_phase(&format!(
            "{DIAGNOSTIC_PREFIX}{launch} launch browser status: catalog={:?}, status={:?}, \
             through_request_write={:?}, wall_consistent={wall_consistent}, \
             client_start_to_begin_worker_ms={pre_begin:?}, begin_to_settle_worker_ms={begin_to_settle:?}, \
             settle_worker_to_client_reply_ms={settle_to_reply:?}, module_queued_ms={module_queued:?}, \
             module_active_to_flush_ms={module_active:?}, outside_module_timing_ms={outside_module:?}, \
             display_store_entry_from_client_reply_ms={display_store_from_reply:?}",
            self.catalog, self.status, self.through_write,
        ));
    }
}

fn record_workers(module: &Path) -> Option<(Option<u64>, Option<u64>)> {
    let rows = fs::read_to_string(module.join("journal").join(CALL_RECORD_FILE)).ok()?;
    let (complete, _) = rows.rsplit_once('\n')?;
    let mut begin = None;
    let mut settle = None;
    for row in complete
        .lines()
        .filter_map(|line| serde_json::from_str::<CallRecord>(line).ok())
    {
        if row.call_key == CALL_KEY {
            if row.state == CallState::Started && row.settled_at_ms.is_none() {
                begin = Some(row.started_at_ms);
            } else if begin == Some(row.started_at_ms) {
                settle = row.settled_at_ms;
            }
        }
    }
    Some((begin, settle))
}

struct DisplaySample {
    queued_ms: u64,
    active_ms: u64,
    held_ms: u64,
    store_ms: u64,
}

fn display_snapshot(module: &Path) -> Option<DisplaySample> {
    fs::read_dir(module.join("display-records"))
        .ok()?
        .flatten()
        .find_map(|file| {
            let path = file.path();
            if path.extension()?.to_str()? != "json" {
                return None;
            }
            // The fixture uses the file store: written and confirmed timestamps
            // (two little-endian u64s), followed by the display payload.
            let bytes = fs::read(path).ok()?;
            let write: DisplayWrite = serde_json::from_slice(bytes.get(16..)?).ok()?;
            if write.call_key != CALL_KEY || write.kind != DisplayKind::Record {
                return None;
            }
            Some(DisplaySample {
                queued_ms: write.body.get("queuedMs")?.as_u64()?,
                active_ms: write.body.get("durationMs")?.as_u64()?,
                held_ms: write
                    .body
                    .get("heldMs")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0),
                store_ms: u64::from_le_bytes(bytes.get(..8)?.try_into().ok()?),
            })
        })
}
