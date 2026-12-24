//! Native Windows sources for the rows admitted by production assembly.

use super::{operator_apps, windows_identity, ComputerPlane};
use cerebellum_computer::app_state::source::{AppStateReadError, InstalledApps, RunningApps};
use cerebellum_computer::platform::windows::app_state::WindowsAppStateSource;
use cerebellum_computer::platform::PlatformDriver;
use cerebellum_core::journal::{JournalStorage, Redactor, SeverityTaxonomy};
use cerebellum_windows::{desk_note, desk_step};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(super) const INVENTORY_BOUND: Duration = Duration::from_secs(2);

pub(super) async fn list_apps(
    running: impl FnOnce() -> Result<RunningApps, AppStateReadError> + Send + 'static,
    installed: impl FnOnce(Duration) -> InstalledApps + Send + 'static,
) -> Result<(RunningApps, InstalledApps), AppStateReadError> {
    // Both readers can spend the whole window in native calls. Run them in
    // parallel so a slow running-identity read cannot starve the Start menu.
    let start = Instant::now();
    let running = move || desk_step!("list_apps.running_apps", running());
    #[cfg(all(feature = "desk-probe", debug_assertions))]
    let running = cerebellum_windows::desk_trace::carry(running);
    let (running, installed) = tokio::join!(
        tokio::task::spawn_blocking(running),
        read_installed(move || installed(INVENTORY_BOUND.saturating_sub(start.elapsed()))),
    );
    Ok((
        running.map_err(|_| AppStateReadError::Unreadable)??,
        installed,
    ))
}

pub(super) async fn read_installed(
    read: impl FnOnce() -> InstalledApps + Send + 'static,
) -> InstalledApps {
    #[cfg(all(feature = "desk-probe", debug_assertions))]
    let read = {
        use cerebellum_windows::desk_trace::{carry, Step};
        carry(move || {
            let step = Step::start("installed_apps");
            let inventory = read();
            step.detail(format_args!(
                "count={} complete={}",
                inventory.apps.len(),
                inventory.complete
            ));
            inventory
        })
    };
    desk_step!(
        "installed_apps.join",
        tokio::task::spawn_blocking(read).await
    )
    .unwrap_or_default()
}

impl<B, R, T, S, D> ComputerPlane<B, R, T, S, D>
where
    R: Redactor,
    T: SeverityTaxonomy,
    S: JournalStorage,
    D: PlatformDriver + 'static,
{
    pub(crate) fn configure_windows_desktop(
        &mut self,
        permissions: cerebellum_computer::platform::PermissionLivenessReport,
        launch_admitted: bool,
        person_input_admitted: bool,
    ) {
        let mut source = WindowsAppStateSource::new(windows_identity::blocked);
        desk_note!(
            "configure_windows_desktop",
            "launch_admitted={launch_admitted}"
        );
        if launch_admitted {
            if let Ok(inventory_source) = desk_step!(
                "LaunchInventory::start",
                source.clone().with_launch_inventory(|name| {
                    operator_apps::identity_blocked(name)
                        || operator_apps::title_names_operator_app(name)
                })
            ) {
                source = inventory_source;
            }
        }
        if person_input_admitted
            && permissions.state(cerebellum_computer::platform::PermissionService::InputMonitoring)
                == cerebellum_computer::platform::PermissionLiveness::Live
        {
            let booked = self.booked_keys();
            source = source.with_person_input_watch(booked.waker());
            // The watch's own thread must not wait for the person, so a task
            // does. Only a test builds a plane outside the runtime.
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(booked.release_whenever_woken());
            }
        }
        self.app_state_source = Arc::new(source);
        // Windows takes no call-time permission recheck; only macOS input
        // permissions can recover after a false startup reading.
        self.permissions = super::permissions::CallPermissions::fixed(permissions);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn windows_list_apps_installed_read_runs_while_running_read_is_stalled() {
        let (installed_started, wait_for_installed) = std::sync::mpsc::channel();
        let (_, inventory) = list_apps(
            move || {
                wait_for_installed
                    .recv_timeout(INVENTORY_BOUND)
                    .map_err(|_| AppStateReadError::Unreadable)?;
                Ok(RunningApps::default())
            },
            move |timeout| {
                assert!(
                    !timeout.is_zero(),
                    "running read consumed the installed budget"
                );
                installed_started.send(()).unwrap();
                InstalledApps {
                    apps: Vec::new(),
                    complete: true,
                }
            },
        )
        .await
        .expect("installed reader did not run while the running reader was stalled");
        assert!(inventory.complete);
    }
}
