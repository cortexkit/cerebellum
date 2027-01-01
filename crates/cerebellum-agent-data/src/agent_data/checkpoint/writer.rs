//! Serialize checkpoint changes and validate reads before using them.

use super::*;
use crate::{agent_data::write_context::AgentDataWrite, private_content::ReplaceError};

/// A prepare snapshot permits an upload retry but is not a request outcome.
/// A final save remembers its request in case the rename cannot be confirmed.
pub(in crate::agent_data) enum Save {
    PrepareSnapshot,
    Final {
        key: WriteKey,
        previous_view: Option<Activated>,
    },
}

enum Saved {
    Durable(Guard, Document),
    #[cfg(unix)]
    Renamed(Guard, Document, bool),
}

impl Participant {
    fn publish_loaded(
        &self,
        marks: &PrivateContent,
        writes: &WriteContext,
        document: Option<&Document>,
    ) -> Outcome<()> {
        // Build the projections before acquiring the terminal's publication lock.
        let activated = document.map(Document::activated_view);
        let imports = document.map(Document::image_imports);
        writes.publish_read(|| {
            marks.publish_activated(activated);
            self.image_imports.replace(imports);
        })
    }

    async fn lock_checkpoint(&self, op: Op) -> Outcome<Guard> {
        let lock = self.state.clone().lock_owned();
        if matches!(op, Op::Describe | Op::Busy | Op::Diverged | Op::Status) {
            return Ok(lock.await);
        }
        let mut io = self.destructive_checkpoint_io.subscribe();
        tokio::select! {
            biased;
            guard = lock => Ok(guard),
            _ = async { let _ = io.wait_for(|busy| *busy).await; } => {
                Err(unavailable("checkpoint write is still running").into())
            }
        }
    }

    pub(in crate::agent_data) fn begin_destructive_io(&self) -> impl Drop + use<> {
        struct Finish(tokio::sync::watch::Sender<bool>);
        impl Drop for Finish {
            fn drop(&mut self) {
                self.0.send_replace(false);
            }
        }
        self.destructive_checkpoint_io.send_replace(true);
        Finish(self.destructive_checkpoint_io.clone())
    }

    pub(in crate::agent_data) async fn load(
        &self,
        marks: &Arc<PrivateContent>,
        writes: &WriteContext,
        request: &Request,
    ) -> Outcome<(Guard, Document, bool)> {
        let Some(path) = self.path.clone() else {
            let mut guard = self.lock_checkpoint(request.op()).await?;
            guard.generation += 1;
            let loaded = self.read_now(&guard.document);
            self.publish_loaded(marks, writes, loaded.as_ref().ok())?;
            let document = loaded?;
            self.released.project(&document);
            return Ok((guard, document, false));
        };
        loop {
            let guard = self.lock_checkpoint(request.op()).await?;
            #[cfg(not(windows))]
            let pending = guard.pending.is_some();
            let replay = guard.pending.as_ref().is_some_and(|key| {
                key.op == request.op() && key.canonical == request.with_sorted_refs().params()
            });
            if replay {
                writes.authorize(AgentDataWrite::OutcomeBearing)?;
            }

            // Windows must rewrite the survivor to establish durability. That
            // is a mutation, unlike the read and Unix directory sync below.
            #[cfg(windows)]
            let guard = self
                .rewrite_if_needed(&path, guard, marks, writes, replay)
                .await?;
            #[cfg(windows)]
            let guard = if replay {
                // A pending checkpoint reply already owns outcome protection.
                // Leave unrelated tombstone recovery for the next request.
                guard
            } else {
                self.recover_released(guard, writes).await?
            };
            let generation = guard.generation;
            drop(guard);

            let path = path.clone();
            #[cfg(not(windows))]
            let synced = Arc::clone(&self.directory_synced);
            #[cfg(any(test, agent_data_fixtures))]
            let after_read = self.after_checkpoint_read.lock().unwrap().take();
            let loaded = tokio::task::spawn_blocking(move || -> Result<Document, ErrorBody> {
                #[cfg(not(windows))]
                if pending {
                    replacement::sync_checkpoint(&path)
                        .map_err(|error| unavailable(error.kind()))?;
                }
                #[cfg(not(windows))]
                let mut document = read_synced(&path, &synced)?;
                #[cfg(windows)]
                let mut document = read(&path)?;
                schema::convert_legacy_stages(&mut document)?;
                #[cfg(any(test, agent_data_fixtures))]
                if let Some(hook) = after_read {
                    hook();
                }
                Ok(document)
            })
            .await
            .map_err(|error| writes.worker_failed(error))?;

            let mut guard = self.lock_checkpoint(request.op()).await?;
            // A read that overlapped another request cannot vouch for the
            // current checkpoint, even if its own I/O eventually succeeded.
            if guard.generation != generation {
                if replay {
                    writes.release_outcome();
                }
                continue;
            }
            #[cfg(any(test, agent_data_fixtures))]
            {
                let hook = self
                    .before_checkpoint_read_publication
                    .lock()
                    .unwrap()
                    .take();
                if let Some(hook) = hook {
                    hook();
                }
            }
            guard.generation += 1;
            self.publish_loaded(marks, writes, loaded.as_ref().ok())?;
            let document = match loaded {
                Ok(document) => document,
                Err(_) if replay => return Err(writes.unknown_outcome()),
                Err(error) => return Err(error.into()),
            };
            let _ = self.released.refresh(self.released_path().as_deref()).await;
            self.released.project(&document);
            #[cfg(unix)]
            if pending {
                // This read synced the same pending write. The detached
                // confirmation only syncs the directory and cannot publish.
                guard.confirming = None;
            }
            let mut protected_replay = false;
            if let Some(key) = guard.pending.take().filter(|_| replay) {
                let cut = request.cut_id().expect("final write has a cut");
                let saved = document
                    .cuts
                    .get(cut.as_str())
                    .and_then(|cut| cut.replies.get(key.op.method()));
                if saved.is_none_or(|reply| reply.request != key.canonical) {
                    // The surviving image has no result for this request.
                    // Let the usual refusal or fresh-write path decide it.
                    writes.release_outcome();
                } else {
                    protected_replay = true;
                }
            }
            return Ok((guard, document, protected_replay));
        }
    }

    #[cfg(windows)]
    async fn rewrite_if_needed(
        &self,
        path: &Path,
        guard: Guard,
        marks: &Arc<PrivateContent>,
        writes: &WriteContext,
        replay: bool,
    ) -> Outcome<Guard> {
        let startup = !self.directory_synced.load(Ordering::SeqCst);
        if !startup && guard.pending.is_none() {
            return Ok(guard);
        }
        let io = self.begin_destructive_io();
        let path = path.to_owned();
        let synced = Arc::clone(&self.directory_synced);
        let (mut guard, result) = tokio::task::spawn_blocking(move || {
            let _io = io;
            let result = (|| {
                if startup {
                    sync_at_start(&path, &synced)?;
                }
                if guard.pending.is_some() {
                    replacement::sync_checkpoint(&path)
                        .map_err(|error| unavailable(error.kind()))?;
                }
                Ok::<_, ErrorBody>(())
            })();
            (guard, result)
        })
        .await
        .map_err(|error| writes.worker_failed(error))?;
        match result {
            Ok(()) => Ok(guard),
            Err(error) => {
                // This request could not vouch for the checkpoint, exactly as
                // when a read fails on Unix. Advance the generation so a
                // privacy retry that began earlier cannot publish its view
                // after this, and close queries until a later request or
                // retry can publish a durable view, whatever view was
                // published before.
                guard.generation += 1;
                self.publish_loaded(marks, writes, None)?;
                if replay {
                    Err(writes.unknown_outcome())
                } else {
                    Err(error.into())
                }
            }
        }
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
        let worker_marks = Arc::clone(marks);
        let image_imports = Arc::clone(&self.image_imports);
        let worker_writes = writes.clone();
        let released = Arc::clone(&self.released);
        let io = path.as_ref().map(|_| self.begin_destructive_io());
        let saved = tokio::task::spawn_blocking(move || -> Outcome<Saved> {
            let _io = io;
            let writes = &worker_writes;
            let marks = &worker_marks;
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
                image_imports.publish(Some(&document));
                guard.document = document.clone();
                released.project(&document);
                return Ok(Saved::Durable(guard, document));
            };
            prepare_file(&path, home.as_deref(), &guard, &document, writes)?;
            match save {
                Save::PrepareSnapshot => {
                    #[cfg(any(test, agent_data_fixtures))]
                    replacement::faults::run(
                        &path,
                        replacement::faults::Point::BeforeSnapshotAuthorization,
                    )
                    .map_err(unavailable)?;
                    writes.authorize(kind)?;
                    replace_intermediate(&path, &bytes)?;
                }
                Save::Final { key, previous_view } => {
                    #[cfg(any(test, agent_data_fixtures))]
                    replacement::faults::run(
                        &path,
                        replacement::faults::Point::BeforeFinalAuthorization,
                    )
                    .map_err(unavailable)?;
                    writes.authorize(kind)?;
                    // Remember the authorized write before entering the
                    // filesystem, including if the blocking worker unwinds.
                    let importing = key.op == Op::Import;
                    guard.pending = Some(key);
                    let _close_on_unwind = CloseOnUnwind(marks, &image_imports);
                    // The importing owners must be blocked before a staged
                    // checkpoint can become visible, even before confirmation.
                    let previous_imports =
                        importing.then(|| image_imports.replace(Some(document.image_imports())));
                    let mut closed = previous_view.is_some();
                    if closed {
                        marks.publish_activated(None);
                    }
                    let rename = replacement::rename(&path, &bytes);
                    #[cfg(unix)]
                    if rename.is_ok() {
                        return Ok(Saved::Renamed(guard, document, closed));
                    }
                    let result = match rename {
                        Ok(()) => replacement::confirm(&path).map_err(ReplaceError::AfterRename),
                        Err(error) => Err(error),
                    };
                    match result {
                        Ok(()) => {}
                        Err(ReplaceError::BeforeRename(error)) => {
                            if let Some(view) = previous_view {
                                marks.publish_activated(Some(view));
                            }
                            if let Some(view) = previous_imports {
                                image_imports.replace(view);
                            }
                            guard.pending = None;
                            writes.release_outcome();
                            return Err(unavailable(error.kind()).into());
                        }
                        Err(ReplaceError::AfterRename(_)) => {
                            image_imports.publish(None);
                            if !closed {
                                marks.publish_activated(None);
                                closed = true;
                            }
                            let mut candidate_survived = false;
                            if !writes.retry_sync(|| {
                                candidate_survived = replacement::sync_replacement(&path, &bytes)?;
                                Ok(())
                            }) || !candidate_survived
                            {
                                return Err(writes.unknown_outcome());
                            }
                        }
                    }
                    publish_final(&path, &document, marks, &image_imports, closed);
                    released.project(&document);
                    guard.pending = None;
                }
            }
            guard.wrote_v3 |= document.is_version_3();
            Ok(Saved::Durable(guard, document))
        })
        .await
        .map_err(|error| writes.worker_failed(error))??;
        match saved {
            Saved::Durable(guard, document) => Ok((guard, document)),
            #[cfg(unix)]
            Saved::Renamed(guard, document, closed) => {
                self.confirm_renamed(guard, document, marks, writes, closed)
                    .await
            }
        }
    }

    #[cfg(unix)]
    async fn confirm_renamed(
        &self,
        mut guard: Guard,
        document: Document,
        marks: &Arc<PrivateContent>,
        writes: &WriteContext,
        mut closed: bool,
    ) -> Outcome<(Guard, Document)> {
        let path = self.path.as_ref().expect("renamed checkpoint has a path");
        let (confirming, finished) = tokio::sync::watch::channel(());
        guard.confirming = Some(finished);
        let first = tokio::task::spawn_blocking({
            let path = path.clone();
            let running = confirming.clone();
            move || {
                let _running = running;
                replacement::confirm(&path)
            }
        });
        let first = writes
            .until_stopped(async { first.await.map_err(|error| writes.worker_failed(error)) })
            .await;
        match first {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {
                self.publish_read_views(marks, None);
                closed = true;
                let retry = tokio::task::spawn_blocking({
                    let path = path.clone();
                    let writes = writes.clone();
                    move || {
                        let _running = confirming;
                        writes.retry_sync(|| replacement::sync_checkpoint(&path))
                    }
                });
                if !writes
                    .until_stopped(async {
                        retry.await.map_err(|error| writes.worker_failed(error))
                    })
                    .await?
                {
                    return Err(writes.unknown_outcome());
                }
            }
            Err(error) => {
                self.publish_read_views(marks, None);
                return Err(error);
            }
        }

        // Only the request holding the lock can publish. If it stopped during
        // confirmation, the worker finishes without touching state and a later
        // call has to sync and read the survivor for itself.
        #[cfg(any(test, agent_data_fixtures))]
        let (mut guard, document) = {
            let path = path.clone();
            let marks = Arc::clone(marks);
            let image_imports = Arc::clone(&self.image_imports);
            tokio::task::spawn_blocking(move || {
                let _close_on_unwind = CloseOnUnwind(&marks, &image_imports);
                publish_final(&path, &document, &marks, &image_imports, closed);
                (guard, document)
            })
            .await
            .map_err(|error| writes.worker_failed(error))?
        };
        #[cfg(not(any(test, agent_data_fixtures)))]
        publish_final(path, &document, marks, &self.image_imports, closed);
        self.released.project(&document);
        guard.pending = None;
        guard.wrote_v3 |= document.is_version_3();
        Ok((guard, document))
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
    #[cfg(any(test, agent_data_fixtures))]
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

// An unwind after rename must leave queries closed until recovery syncs the survivor.
struct CloseOnUnwind<'a>(&'a PrivateContent, &'a ImageImports);
impl Drop for CloseOnUnwind<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.publish_activated(None);
            self.1.publish(None);
        }
    }
}

fn publish_final(
    _path: &Path,
    document: &Document,
    marks: &PrivateContent,
    image_imports: &ImageImports,
    closed: bool,
) {
    #[cfg(any(test, agent_data_fixtures))]
    replacement::faults::run(_path, replacement::faults::Point::BeforePublication)
        .expect("publication observation cannot fail");
    if closed {
        marks.publish_activated(Some(document.activated_view()));
    }
    image_imports.publish(Some(document));
    #[cfg(any(test, agent_data_fixtures))]
    replacement::faults::run(_path, replacement::faults::Point::AfterPublication)
        .expect("publication observation cannot fail");
}
