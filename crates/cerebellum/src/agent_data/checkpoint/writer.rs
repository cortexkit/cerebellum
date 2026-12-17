//! Write and recover checkpoint images while holding the owned checkpoint lock.

use super::*;
use crate::{private_content::ReplaceError, terminal_arbiter::AgentDataWrite};

/// A prepare snapshot permits an upload retry but is not a request outcome.
/// A final save remembers its request in case the rename cannot be confirmed.
pub(in crate::agent_data) enum Save {
    PrepareSnapshot,
    Final {
        key: WriteKey,
        previous_view: Option<Activated>,
    },
}

impl Participant {
    pub(in crate::agent_data) async fn load(
        &self,
        mut guard: Guard,
        marks: &Arc<PrivateContent>,
        writes: &WriteContext,
        request: &Request,
    ) -> Outcome<(Guard, Document)> {
        guard.generation += 1;
        let Some(path) = self.path.clone() else {
            let loaded = self.read_now(&guard.document);
            marks.publish_activated(loaded.as_ref().ok().map(Document::activated_view));
            return Ok((guard, loaded?));
        };
        let synced = Arc::clone(&self.directory_synced);
        let marks = Arc::clone(marks);
        let worker_writes = writes.clone();
        let replay = guard.pending.as_ref().is_some_and(|key| {
            key.op == request.op() && key.canonical == request.with_sorted_refs().params()
        });
        let cut = replay.then(|| {
            request
                .cut_id()
                .expect("final write has a cut")
                .as_str()
                .to_owned()
        });
        tokio::task::spawn_blocking(move || {
            let writes = &worker_writes;
            if guard.pending.is_some() {
                if replay {
                    writes.authorize(AgentDataWrite::OutcomeBearing)?;
                }
                if let Err(error) = replacement::sync_checkpoint(&path) {
                    return Err(if replay {
                        writes.unknown_outcome()
                    } else {
                        unavailable(error.kind()).into()
                    });
                }
            }
            let loaded = read_synced(&path, &synced).and_then(|mut document| {
                schema::convert_legacy_stages(&mut document)?;
                Ok(document)
            });
            marks.publish_activated(loaded.as_ref().ok().map(Document::activated_view));
            let document = match loaded {
                Ok(document) => document,
                Err(_) if replay => return Err(writes.unknown_outcome()),
                Err(error) => return Err(error.into()),
            };
            if let (Some(key), Some(cut)) = (guard.pending.take(), cut) {
                let saved = document
                    .cuts
                    .get(&cut)
                    .and_then(|cut| cut.replies.get(key.op.method()));
                if saved.is_none_or(|reply| reply.request != key.canonical) {
                    // The surviving image has no result for this request.
                    // Let the usual refusal or fresh-write path decide it.
                    writes.release_outcome();
                }
            }
            Ok((guard, document))
        })
        .await
        .map_err(|error| writes.worker_failed(error))?
    }

    pub(in crate::agent_data) async fn save(
        &self,
        document: Document,
        mut guard: Guard,
        marks: &Arc<PrivateContent>,
        writes: &WriteContext,
        save: Save,
    ) -> Outcome<(Guard, Document)> {
        let path = self.path.clone();
        let home = self.data_home.clone();
        let marks = Arc::clone(marks);
        let worker_writes = writes.clone();
        tokio::task::spawn_blocking(move || {
            let writes = &worker_writes;
            let bytes = admission::admit(&document, 0)?;
            let final_write = matches!(save, Save::Final { .. });
            let kind = if final_write {
                AgentDataWrite::OutcomeBearing
            } else {
                AgentDataWrite::Intermediate
            };
            let Some(path) = path else {
                writes.authorize(kind)?;
                if matches!(
                    save,
                    Save::Final {
                        previous_view: Some(_),
                        ..
                    }
                ) {
                    marks.publish_activated(Some(document.activated_view()));
                }
                guard.document = document.clone();
                return Ok((guard, document));
            };
            prepare_file(&path, home.as_deref(), &guard, &document, writes)?;
            match save {
                Save::PrepareSnapshot => {
                    #[cfg(test)]
                    replacement::faults::run(
                        &path,
                        replacement::faults::Point::BeforeSnapshotAuthorization,
                    )
                    .map_err(unavailable)?;
                    writes.authorize(kind)?;
                    replace_intermediate(&path, &bytes)?;
                }
                Save::Final { key, previous_view } => {
                    #[cfg(test)]
                    replacement::faults::run(
                        &path,
                        replacement::faults::Point::BeforeFinalAuthorization,
                    )
                    .map_err(unavailable)?;
                    writes.authorize(kind)?;
                    // Remember the authorized write before entering the
                    // filesystem, including if the blocking worker unwinds.
                    guard.pending = Some(key);
                    let result =
                        replace_final(&path, &bytes, &document, &marks, writes, previous_view);
                    if !matches!(result, Err(Failure::Silent)) {
                        guard.pending = None;
                    }
                    result?;
                }
            }
            guard.wrote_v3 |= document.is_version_3();
            Ok((guard, document))
        })
        .await
        .map_err(|error| writes.worker_failed(error))?
    }
}

fn prepare_file(
    path: &Path,
    home: Option<&Path>,
    guard: &Guard,
    document: &Document,
    writes: &WriteContext,
) -> Outcome<()> {
    let first_v3 = document.is_version_3() && !guard.wrote_v3;
    if first_v3 {
        replacement::sync_migration_chain(home.ok_or_else(|| unavailable("no durable data home"))?)
            .map_err(unavailable)?;
    }
    let floor = floor_path(path);
    let recorded = read_floor(&floor)?;
    if guard.wrote_v3 && recorded < CHECKPOINT_READ_FORMAT.version {
        return Err(floor_refused("does not name the version 3 checkpoint").into());
    }
    if first_v3 {
        if !path.try_exists().map_err(unavailable)? {
            let empty = serde_json::to_vec(&Document::default()).map_err(unavailable)?;
            writes.authorize(AgentDataWrite::Intermediate)?;
            replace_intermediate(path, &empty)?;
        }
        // The bootstrap may have installed the file but failed its sync on a
        // previous call. Never enter the floor raise on an unsynced entry.
        replacement::sync_checkpoint(path).map_err(unavailable)?;
        writes.authorize(AgentDataWrite::Intermediate)?;
        raise(path, floor, CHECKPOINT_READ_FORMAT)?;
        // An already raised floor may have skipped its own directory sync.
        replacement::sync_checkpoint(path).map_err(unavailable)?;
    } else if recorded < CHECKPOINT_WRITE_FORMAT.version {
        writes.authorize(AgentDataWrite::Intermediate)?;
        raise(path, floor, CHECKPOINT_WRITE_FORMAT)?;
    }
    Ok(())
}

fn raise(_path: &Path, floor: PathBuf, format: DurableFormat) -> Result<(), ErrorBody> {
    #[cfg(test)]
    replacement::faults::run(_path, replacement::faults::Point::FloorRaise).map_err(unavailable)?;
    FormatFloor::at(floor).raise(format).map_err(unavailable)
}

fn replace_intermediate(path: &Path, bytes: &[u8]) -> Result<(), ErrorBody> {
    replacement::replace(path, bytes).map_err(|error| match error {
        ReplaceError::BeforeRename(error) | ReplaceError::AfterRename(error) => {
            unavailable(error.kind())
        }
    })
}

fn replace_final(
    path: &Path,
    bytes: &[u8],
    document: &Document,
    marks: &PrivateContent,
    writes: &WriteContext,
    previous_view: Option<Activated>,
) -> Outcome<()> {
    // If a worker unwinds after rename, recovery must re-sync before queries
    // can use the activated view again, even if the operation didn't change it.
    struct CloseOnUnwind<'a>(&'a PrivateContent);
    impl Drop for CloseOnUnwind<'_> {
        fn drop(&mut self) {
            if std::thread::panicking() {
                self.0.publish_activated(None);
            }
        }
    }
    let _close_on_unwind = CloseOnUnwind(marks);
    let mut closed = previous_view.is_some();
    if closed {
        marks.publish_activated(None);
    }
    match replacement::replace(path, bytes) {
        Ok(()) => {}
        Err(ReplaceError::BeforeRename(error)) => {
            if let Some(view) = previous_view {
                marks.publish_activated(Some(view));
            }
            writes.release_outcome();
            return Err(unavailable(error.kind()).into());
        }
        Err(ReplaceError::AfterRename(_)) => {
            if !closed {
                marks.publish_activated(None);
                closed = true;
            }
            let mut candidate_survived = false;
            if !writes.retry_sync(|| {
                candidate_survived = replacement::sync_replacement(path, bytes)?;
                Ok(())
            }) || !candidate_survived
            {
                return Err(writes.unknown_outcome());
            }
        }
    }
    #[cfg(test)]
    replacement::faults::run(path, replacement::faults::Point::BeforePublication)
        .expect("publication observation cannot fail");
    if closed {
        marks.publish_activated(Some(document.activated_view()));
    }
    #[cfg(test)]
    replacement::faults::run(path, replacement::faults::Point::AfterPublication)
        .expect("publication observation cannot fail");
    // Outcome authorization remains held until reply selection.
    Ok(())
}
