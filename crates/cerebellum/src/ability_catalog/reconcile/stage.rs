use std::{collections::BTreeMap, sync::Arc};

use tokio::{
    task::spawn_blocking,
    time::{timeout_at, Instant},
};

use super::{
    call_code,
    generation::Generation,
    records::{AppliedSnapshot, InstalledPackage},
    Failure, Reconciler, DEADLINE, UNAVAILABLE,
};
use crate::ability_catalog::{
    module_load::read_loadable_package,
    reader::{CatalogReadRoute, CatalogReader, ReadError},
    remaining,
    verify::VerifyError,
};

impl Reconciler {
    pub(super) async fn verify_target(
        &self,
        route: &mut dyn CatalogReadRoute,
        generation: &Generation,
        revision: u64,
        deadline: Instant,
    ) -> Result<
        (
            AppliedSnapshot,
            Vec<Arc<crate::ability_catalog::copy_store::Hold>>,
        ),
        Failure,
    > {
        let mut packages = BTreeMap::new();
        let mut holds = Vec::new();
        let id = Some(generation.id.as_str());
        let mut reader = CatalogReader::new(route, deadline);
        for (name, entry) in &generation.abilities {
            let copies = Arc::clone(&self.copies);
            let pin = entry.pin.clone();
            let verified = spawn_blocking(move || copies.load_prefetched(&pin));
            let (package, hold) = match timeout_at(deadline, verified)
                .await
                .map_err(|_| Failure::new(id, DEADLINE))?
                .map_err(|_| Failure::new(id, UNAVAILABLE))?
                .map_err(|_| Failure::new(id, UNAVAILABLE))?
            {
                Some((spec, copy)) => (
                    InstalledPackage::verified(entry.incarnation.clone(), spec, &copy.package),
                    copy.into_hold(),
                ),
                None => {
                    let verified = read_loadable_package(&mut reader, &entry.pin, deadline)
                        .await
                        .map_err(|error| {
                            self.copies.health.record(&entry.pin, &error);
                            Failure::new(id, verify_code(error))
                        })?;
                    let package = InstalledPackage::verified(
                        entry.incarnation.clone(),
                        verified.spec.clone(),
                        &verified.package,
                    );
                    let copies = Arc::clone(&self.copies);
                    let publish = spawn_blocking(move || {
                        remaining(deadline).map_err(|error| error.code)?;
                        copies
                            .stage(verified)
                            .and_then(|copy| copy.publish())
                            .map_err(|_| UNAVAILABLE.to_owned())
                    });
                    let hold = timeout_at(deadline, publish)
                        .await
                        .map_err(|_| Failure::new(id, DEADLINE))?
                        .map_err(|_| Failure::new(id, UNAVAILABLE))?
                        .map_err(|code| Failure::new(id, code))?;
                    self.copies
                        .health
                        .clear_staged(std::slice::from_ref(&entry.pin));
                    (package, hold)
                }
            };
            packages.insert(name.clone(), package);
            holds.push(hold);
        }
        Ok((
            AppliedSnapshot {
                revision,
                generation_id: Some(generation.id.clone()),
                packages,
            },
            holds,
        ))
    }
}

fn verify_code(error: VerifyError) -> String {
    match error.refusal() {
        Ok((code, _)) => code.into(),
        Err(ReadError::Call(error)) => call_code(error),
        Err(ReadError::Deadline) => DEADLINE.into(),
        Err(_) => UNAVAILABLE.into(),
    }
}
