use super::*;

const RETRY_DELAY: Duration = Duration::from_secs(3);
type Loaded = (u64, Vec<CallRecord>);

/// A write may have reached disk even when the caller never installed its row.
#[derive(Debug)]
pub(super) struct Recovery(Option<UncertainRow>);

#[derive(Debug)]
struct UncertainRow {
    record: CallRecord,
    before: Option<CallRecord>,
    interrupted: Option<CallRecord>,
}

impl Recovery {
    pub(super) fn new(inner: &Inner, incoming: Option<&CallRecord>) -> Self {
        Self(incoming.map(|record| {
            UncertainRow {
                record: record.clone(),
                before: inner
                    .entries
                    .get(&(record.principal.clone(), record.call_key.clone()))
                    .map(|entry| entry.record.clone()),
                interrupted: None,
            }
        }))
    }
}

pub(super) fn read_complete(
    storage: &dyn CallRecordStorage,
) -> Result<Option<Loaded>, CallRecordError> {
    let Some(bytes) = storage.load()? else {
        return Ok(None);
    };
    // Validate before truncating so a malformed complete row or an unsupported
    // version is left alone. A partial row can end in the middle of a character.
    let end = bytes
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |i| i + 1);
    let complete = &bytes[..end];
    let parsed = parse_versioned(complete)?;
    if end < bytes.len() {
        storage.truncate_tail(complete, parsed.0)?;
    }
    Ok((end != 0).then_some(parsed))
}

impl Entry {
    pub(super) fn from_disk(record: CallRecord) -> Self {
        Self {
            replay_tool: None,
            ability_grant: None,
            mail_admission: Default::default(),
            mail_reply_policy: None,
            mail_unheld_success: false,
            success_unheld: false,
            ability_withheld: false,
            browser_resume: None,
            browser_hold: None,
            resumed_result: false,
            consent_ended: false,
            held_dispatched: false,
            record,
            conversation_key: String::new(),
            ask_id: None,
            reply: None,
            reply_bytes: 0,
            cached_at: None,
            late_seq: None,
        }
    }
}

impl CallRecords {
    pub(crate) fn file_unavailable(&self) -> bool {
        self.broken.load(Ordering::Relaxed)
    }

    pub(super) fn try_recover(
        &self,
        inner: &mut Inner,
        now_ms: u64,
    ) -> Result<(), CallRecordError> {
        let Some(error) = inner.broken.clone() else {
            return Ok(());
        };
        let now = Instant::now();
        if inner.retry_after.is_some_and(|after| now < after) {
            return Err(error);
        }
        let Some(mut recovery) = inner.recovery.take() else {
            return Err(error);
        };
        // The record lock covers reading, truncating and all writes. Start the
        // delay after the attempt so a slow failure cannot cause a retry loop.
        let result = self.recover(inner, &mut recovery, now_ms);
        inner.retry_after = Some(Instant::now() + RETRY_DELAY);
        if let Err((error, retry)) = result {
            inner.broken = Some(error.clone());
            if retry {
                inner.recovery = Some(recovery);
            }
            return Err(error);
        }
        inner.broken = None;
        self.broken.store(false, Ordering::Relaxed);
        Ok(())
    }

    fn recover(
        &self,
        inner: &mut Inner,
        recovery: &mut Recovery,
        now_ms: u64,
    ) -> Result<(), (CallRecordError, bool)> {
        let conflict = || {
            (
                CallRecordError::Corrupt(
                    "the call records changed while they could not be saved".into(),
                ),
                false,
            )
        };
        let (version, rows) = read_complete(self.storage.as_ref())
            .map_err(|error| (error, true))?
            .ok_or_else(conflict)?;
        if version < inner.file_version {
            return Err(conflict());
        }
        if let Some(UncertainRow {
            record,
            before,
            interrupted,
        }) = &mut recovery.0
        {
            let key = (record.principal.clone(), record.call_key.clone());
            let last = rows
                .iter()
                .rev()
                .find(|row| row.principal == key.0 && row.call_key == key.1);
            if before.as_ref().is_some_and(|known| {
                last.is_none_or(|saved| saved.started_at_ms != known.started_at_ms)
            }) {
                return Err(conflict());
            }
            if last == Some(record) || interrupted.as_ref().is_some_and(|row| last == Some(row)) {
                let current = inner.entries.get(&key).map(|entry| &entry.record);
                if current != Some(record) {
                    if current != before.as_ref() {
                        return Err(conflict());
                    }
                    let mut record = record.clone();
                    if record.state == CallState::Started {
                        record.state = CallState::Unknown;
                    }
                    if late::reconcile_record(&mut record, now_ms) {
                        let ending = interrupted.get_or_insert(record);
                        let bytes = line(ending).map_err(|error| (error, false))?;
                        self.storage
                            .append(&bytes, version)
                            .map_err(|error| (error, true))?;
                        record = ending.clone();
                    }
                    self.install_recovered_row(inner, key, record);
                }
            }
        }
        inner.file_version = version;
        Ok(())
    }

    fn install_recovered_row(&self, inner: &mut Inner, key: Key, record: CallRecord) {
        let has_result = late::result_time(&record).is_some();
        if let Some(entry) = inner.entries.get_mut(&key) {
            entry.clear_browser_request();
            entry.record = record;
            entry.late_seq = None;
            // A cached reply from before the uncertain write no longer
            // describes the record. Other calls keep their cached replies.
            entry.reply = None;
            entry.cached_at = None;
            inner.cached_bytes -= std::mem::take(&mut entry.reply_bytes);
            inner.cached.retain(|cached| cached != &key);
        } else {
            inner.entries.insert(key.clone(), Entry::from_disk(record));
        }
        inner.handoffs.retain(|_, held| held != &key);
        if has_result {
            late::next_seq(inner, &key);
            if let Some(result) = late::settled_result(&inner.entries[&key].record) {
                self.publish_late_notice(
                    inner,
                    &key,
                    crate::event_publish::late_result_outcome(&result, false),
                );
            }
        }
    }
}
