use tokio::{
    sync::Semaphore,
    task::spawn_blocking,
    time::{timeout_at, Instant},
};

use super::{
    reader::{CallError, CatalogReader, ReadError},
    verify::{read_archived_package, Pin, VerifiedPackage, VerifyError},
};

// Checking a card, prefetching, and reconciling without a cached copy all use
// one slot, even when they are loading different modules.
static COMPILE_SLOT: Semaphore = Semaphore::const_new(1);

#[cfg(any(test, permission_fixtures))]
tokio::task_local! {
    // Paused-clock tests must not advance their deadlines while another runtime compiles.
    pub static TEST_COMPILE_SLOT: &'static Semaphore;
}

pub async fn read_loadable_package(
    reader: &mut CatalogReader<'_>,
    pin: &Pin,
    deadline: Instant,
) -> Result<VerifiedPackage, VerifyError> {
    let verified = read_archived_package(reader, pin).await?;
    let slot = &COMPILE_SLOT;
    #[cfg(any(test, permission_fixtures))]
    let slot = TEST_COMPILE_SLOT.try_with(|slot| *slot).unwrap_or(slot);
    compile(slot, deadline, move || {
        verified.validate_module()?;
        Ok(verified)
    })
    .await
}

async fn compile<T: Send + 'static>(
    slots: &'static Semaphore,
    deadline: Instant,
    load: impl FnOnce() -> Result<T, VerifyError> + Send + 'static,
) -> Result<T, VerifyError> {
    let expired = || VerifyError::Rpc(ReadError::Deadline, None);
    if Instant::now() >= deadline {
        return Err(expired());
    }
    let permit = timeout_at(deadline, slots.acquire())
        .await
        .map_err(|_| expired())?
        .map_err(|_| VerifyError::Rpc(ReadError::Call(CallError::Transport), None))?;
    let work = spawn_blocking(move || {
        // The waiter can time out while the worker is queued or already compiling.
        // Keep the slot in the worker and do not start a compile after expiry.
        let _permit = permit;
        if Instant::now() >= deadline {
            return Err(expired());
        }
        load()
    });
    timeout_at(deadline, work)
        .await
        .map_err(|_| expired())?
        .map_err(|_| VerifyError::Rpc(ReadError::Call(CallError::Transport), None))?
}

#[cfg(test)]
mod tests;
