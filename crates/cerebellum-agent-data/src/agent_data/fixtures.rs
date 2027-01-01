use super::*;

pub enum ReadPoint {
    AfterLoad,
    BeforePublication,
}

impl Participant {
    pub fn at_checkpoint_for_test(path: PathBuf, requires_persistence: bool) -> Self {
        Self {
            path: Some(path),
            requires_persistence,
            ..Self::in_memory()
        }
    }

    pub fn checkpoint_path_for_test(&self) -> &Option<PathBuf> {
        &self.path
    }

    pub fn sync_checkpoint_for_test(&self) {
        if let Some(path) = &self.path {
            let _ = checkpoint::sync_at_start(path, &self.directory_synced);
        }
    }

    pub fn use_isolated_waiting_for_test(&self) {
        *self.waiting.lock().unwrap() = waiting::Source::Isolated;
    }

    pub async fn lock_checkpoint_for_test(&self) -> impl Drop + '_ {
        self.state.lock().await
    }

    /// Observe the in-flight confirmation without holding the checkpoint lock.
    #[cfg(unix)]
    pub async fn checkpoint_confirmation_for_test(
        &self,
    ) -> Option<tokio::sync::watch::Receiver<()>> {
        self.state.lock().await.confirming.clone()
    }

    pub async fn cut_is_compact_for_test(&self, cut: &str) -> bool {
        let state = self.state.lock().await;
        let cut = &state.document.cuts[cut];
        cut.payloads.is_empty() && cut.refs.is_none()
    }

    pub fn read_hook_for_test(&self, point: ReadPoint) -> &Mutex<Option<Box<dyn FnOnce() + Send>>> {
        match point {
            ReadPoint::AfterLoad => &self.after_checkpoint_read,
            ReadPoint::BeforePublication => &self.before_checkpoint_read_publication,
        }
    }

    pub fn drain_hook_for_test(&self) -> &Mutex<Option<tokio::sync::oneshot::Sender<()>>> {
        &self.released.before_drain_wait
    }
}
