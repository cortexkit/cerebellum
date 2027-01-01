use super::*;

/// A checked registry route with the real restriction reader, but no bus or
/// service. Tests control exactly when an inventory or access reply changes.
pub(crate) struct SourceRegistry {
    rig: Rig,
    peer: Peer,
    pub(crate) task: Arc<Task>,
}

impl SourceRegistry {
    pub(crate) async fn new(limits: &[(&str, u64, bool)], rows: &[(&str, Value)]) -> Self {
        Self::with_authority(limits, rows, true, Some(ID)).await
    }

    pub(crate) async fn with_authority(
        limits: &[(&str, u64, bool)],
        rows: &[(&str, Value)],
        persist: bool,
        machine: Option<&str>,
    ) -> Self {
        let peer = Peer::default();
        peer.inventory(inventory(1, limits));
        for (owner, reply) in rows {
            peer.access(owner, reply.clone());
        }
        let rig = Rig::new(peer.clone(), true, machine, None);
        rig.snapshot().await.unwrap();
        if persist {
            rig.persist();
        }
        let task = Arc::new(Task {
            lease: Arc::clone(&rig.lease.0),
            worker: tokio::spawn(pending()),
            reader: Arc::clone(&rig.reader),
        });
        Self { rig, peer, task }
    }

    pub(crate) const MACHINE: &'static str = ID;
    pub(crate) const FIRST: &'static str = A;
    pub(crate) const SECOND: &'static str = B;

    pub(crate) fn store(&self) -> Arc<AbilityGrants> {
        Arc::clone(&self.rig.store)
    }

    pub(crate) fn home(&self) -> &std::path::Path {
        self.rig.home.path()
    }

    pub(crate) fn calls(&self) -> (usize, usize) {
        (self.peer.count(RESTRICTIONS), self.peer.count(ACCESS))
    }

    pub(crate) fn reply(
        position: u64,
        limit: u64,
        residence: &str,
        residence_rev: u64,
        rows: Vec<Value>,
    ) -> Value {
        let mut reply = access(position, limit, true, residence, residence_rev);
        reply["assignments"] = json!(rows);
        reply
    }

    pub(crate) fn replace(
        &self,
        position: u64,
        limits: &[(&str, u64, bool)],
        rows: &[(&str, Value)],
    ) {
        self.peer.inventory(inventory(position, limits));
        for (owner, reply) in rows {
            self.peer.access(owner, reply.clone());
        }
        self.rig.lease.update(Update::MarkerChanged);
    }

    pub(crate) fn close(&self) {
        self.rig.lease.update(Update::Closed);
    }
}
