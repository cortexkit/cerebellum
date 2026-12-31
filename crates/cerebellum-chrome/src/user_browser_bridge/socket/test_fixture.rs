use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use tokio::time::timeout;

const HANG_GUARD: Duration = Duration::from_secs(3);

pub struct PrivateDirectory(pub PathBuf);

impl PrivateDirectory {
    pub fn create() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "ck-admission-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        cerebellum_core::private_fs::create_dir(&path).unwrap();
        Self(path)
    }

    pub fn socket_path(&self) -> PathBuf {
        self.0.join("bridge.sock")
    }
}

impl Drop for PrivateDirectory {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[derive(Default)]
pub struct Pause {
    released: Mutex<bool>,
    ready: Condvar,
}

impl Pause {
    pub fn wait(&self) {
        let guard = self.released.lock().unwrap();
        drop(self.ready.wait_while(guard, |released| !*released).unwrap());
    }

    pub fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.ready.notify_all();
    }
}

#[derive(Default)]
pub struct ReleaseOnDrop(pub Arc<Pause>);

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        self.0.release();
    }
}
pub async fn connect(path: &Path) -> UnixStream {
    timeout(HANG_GUARD, UnixStream::connect(path))
        .await
        .unwrap()
        .unwrap()
}

pub fn bind_with_test_verifier(
    bridge: UserBrowserBridge,
    path: PathBuf,
    run: impl Fn() + Send + Sync + 'static,
) -> io::Result<BridgeListener> {
    BridgeListener::bind_at(
        bridge,
        path,
        Arc::new(move |_| {
            run();
            Ok((PeerEvidence::Test { _retained: None }, Withdrawal::never()))
        }),
        Arc::new(check_legacy_parent),
    )
}
