//! The desktop launch stays on one native thread until ptrace detaches.

use std::time::Duration;

use cerebellum_linux::desktop_entry::Snapshot;
use cerebellum_linux::identity::IdentityReader;
use cerebellum_linux::session::Environment;
use cerebellum_linux::{
    spawn_desktop_barred, DesktopBarredChild, DesktopChild, DesktopExit, DesktopReaper,
    ProcessControlError, ProcessGeneration,
};

mod program;
pub use program::program_from_readings;

pub struct Released {
    child: DesktopChild,
    pid: u32,
}

#[derive(Debug, Eq, PartialEq)]
pub enum Settle {
    Running(u32),
    Exited(DesktopExit),
    Unknown,
}

pub fn release(
    snapshot: &Snapshot,
    identity: &IdentityReader,
    environment: &Environment,
    check_session: impl Fn() -> Result<(), &'static str>,
    check_cancelled: impl Fn() -> Result<(), &'static str>,
    place_scope: impl FnOnce(ProcessGeneration) -> Result<(), &'static str>,
    begin_release: impl FnOnce() -> bool,
) -> Result<Released, &'static str> {
    snapshot
        .recheck(identity)
        .map_err(|reason| reason.reason())?;
    check_session()?;
    check_cancelled()?;
    let child = match spawn_desktop_barred(snapshot.executable(), snapshot.arguments(), environment)
    {
        Ok(child) => child,
        Err(_) => {
            snapshot
                .recheck(identity)
                .map_err(|reason| reason.reason())?;
            return Err("launch_entry_unsupported");
        }
    };
    let generation = child.generation();
    snapshot
        .check_stopped(identity, generation)
        .map_err(|reason| reason.reason())?;
    place_scope(generation)?;
    let reaper = child.prepare_reaper().map_err(|_| "backend_unavailable")?;
    snapshot
        .check_stopped(identity, generation)
        .map_err(|reason| reason.reason())?;
    check_session()?;
    snapshot
        .check_paths_unchanged()
        .map_err(|reason| reason.reason())?;
    check_cancelled()?;
    let child = release_at_boundary(child, reaper, begin_release)?;
    Ok(Released {
        child,
        pid: generation.pid,
    })
}

trait Detach {
    type Reaper;
    type Released;

    fn release_at_detach(
        self,
        reaper: Self::Reaper,
        enter: impl FnOnce() -> bool,
    ) -> Result<Option<Self::Released>, ProcessControlError>;
}

impl Detach for DesktopBarredChild {
    type Reaper = DesktopReaper;
    type Released = DesktopChild;

    fn release_at_detach(
        self,
        reaper: DesktopReaper,
        enter: impl FnOnce() -> bool,
    ) -> Result<Option<DesktopChild>, ProcessControlError> {
        DesktopBarredChild::release_at_detach(self, reaper, enter)
    }
}

fn release_at_boundary<T: Detach>(
    child: T,
    reaper: T::Reaper,
    enter: impl FnOnce() -> bool,
) -> Result<T::Released, &'static str> {
    child
        .release_at_detach(reaper, enter)
        .map_err(|_| "image_replaced_since_launch")?
        .ok_or("cancelled")
}

impl Released {
    pub async fn settle(self) -> Settle {
        match self.child.exit_within(Duration::from_secs(2)).await {
            Ok(Some(exit)) => Settle::Exited(exit),
            Err(_) => Settle::Unknown,
            Ok(None) => Settle::Running(self.pid),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_state::LaunchLatch;
    use std::{cell::Cell, sync::Barrier};

    struct StoppedChild<'a>(&'a Cell<bool>);

    impl Detach for StoppedChild<'_> {
        type Reaper = ();
        type Released = &'static str;

        fn release_at_detach(
            self,
            (): (),
            enter: impl FnOnce() -> bool,
        ) -> Result<Option<Self::Released>, ProcessControlError> {
            self.0.set(true);
            Ok(enter().then_some("native release issued"))
        }
    }

    #[test]
    fn linux_open_app_admits_only_after_the_detach_generation_check() {
        let checked = Cell::new(false);
        let result = release_at_boundary(StoppedChild(&checked), (), || {
            assert!(
                checked.get(),
                "admission preceded the final generation read"
            );
            true
        });
        assert_eq!(result, Ok("native release issued"));
    }

    #[test]
    fn linux_open_app_stop_and_native_release_order_on_the_latch() {
        for stop_first in [true, false] {
            let latch = LaunchLatch::default();
            let arrived = Barrier::new(2);
            let resume = Barrier::new(2);
            std::thread::scope(|scope| {
                let worker = scope.spawn(|| {
                    release_at_boundary(StoppedChild(&Cell::new(false)), (), || {
                        if stop_first {
                            arrived.wait();
                            resume.wait();
                        }
                        let admitted = latch.start();
                        if !stop_first {
                            arrived.wait();
                            resume.wait();
                        }
                        admitted
                    })
                });
                arrived.wait();
                let may_have_run = latch.stop();
                resume.wait();
                assert_eq!(may_have_run, !stop_first);
                assert_eq!(
                    worker.join().unwrap(),
                    if stop_first {
                        Err("cancelled")
                    } else {
                        Ok("native release issued")
                    }
                );
            });
        }
    }
}
