//! The live `computer_use.app_use` setting.
//!
//! Each call takes the latest effective mode delivered by the daemon. A
//! foreground setting that the daemon did not attest as approved still needs
//! the person's operator confirmation, held only in memory.
//!
use std::sync::{Mutex, MutexGuard};

use cerebellum_core::config::AppUse;

use cerebellum_permissions::agent_grants::app_use_approval::Approval;

pub const SUMMARY: &str = "Let Fonsos bring apps to the front and type into them";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AppUseSettings {
    pub app_use: AppUse,
    pub approved: bool,
}

#[derive(Default)]
pub struct LiveAppUse {
    settings: Mutex<AppUseSettings>,
    approval: Approval<AppUse>,
}

impl LiveAppUse {
    #[cfg(any(test, desktop_fixtures))]
    pub(crate) fn approved_for_test(app_use: AppUse) -> Self {
        let live = Self::default();
        live.apply(AppUseSettings {
            app_use,
            approved: true,
        });
        live
    }

    fn lock(&self) -> MutexGuard<'_, AppUseSettings> {
        self.settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(any(test, desktop_fixtures, target_os = "macos", target_os = "windows"))]
    pub(crate) fn apply(&self, settings: AppUseSettings) {
        let mut current = self.lock();
        *current = settings;
        self.approval
            .observe((!settings.approved).then_some(settings.app_use));
    }

    pub(crate) fn settings_for_call(&self) -> AppUseSettings {
        let current = self.lock();
        self.approval
            .observe((!current.approved).then_some(current.app_use));
        *current
    }

    pub(crate) async fn approved_mode(
        &self,
        settings: AppUseSettings,
        cancel: &cerebellum_permissions::cancel_handle::CancelHandle,
    ) -> AppUse {
        if settings.approved {
            settings.app_use
        } else {
            resolve(&self.approval, settings.app_use, cancel).await
        }
    }
}

#[cfg(any(test, desktop_fixtures))]
pub(crate) mod fixtures {
    use super::*;
    use cerebellum_permissions::cancel_handle::CancelHandle;

    pub trait LiveAppUseFixture {
        fn approved_for_test(mode: AppUse) -> Self;
        fn apply(&self, settings: AppUseSettings);
        fn settings_for_call(&self) -> AppUseSettings;
        fn approved_mode(
            &self,
            settings: AppUseSettings,
            cancel: &CancelHandle,
        ) -> impl std::future::Future<Output = AppUse>;
    }

    impl LiveAppUseFixture for LiveAppUse {
        fn approved_for_test(mode: AppUse) -> Self {
            Self::approved_for_test(mode)
        }
        fn apply(&self, settings: AppUseSettings) {
            self.apply(settings);
        }
        fn settings_for_call(&self) -> AppUseSettings {
            self.settings_for_call()
        }
        fn approved_mode(
            &self,
            settings: AppUseSettings,
            cancel: &CancelHandle,
        ) -> impl std::future::Future<Output = AppUse> {
            self.approved_mode(settings, cancel)
        }
    }
}

pub async fn resolve(
    approval: &Approval<AppUse>,
    mode: AppUse,
    cancel: &cerebellum_permissions::cancel_handle::CancelHandle,
) -> AppUse {
    if mode == AppUse::Background {
        return mode;
    }
    match approval.confirm(mode, SUMMARY, cancel, || {}).await {
        Ok(()) => AppUse::Foreground,
        Err(reason) => {
            crate::computer_capability::picture_slot::app_use_note(format!(
                "Using background mode: {}.",
                reason.line()
            ));
            AppUse::Background
        }
    }
}

tokio::task_local! {
    /// The mode the running `computer_use` call was admitted under, read once
    /// when the call arrived so every step of the call agrees on it.
    static CALL_APP_USE: AppUse;
}

/// Run `work` as a call whose mode is `mode`.
pub(crate) async fn scope<F: std::future::Future>(mode: AppUse, work: F) -> F::Output {
    CALL_APP_USE.scope(mode, work).await
}

/// The mode of the `computer_use` call this task is serving, or `None`
/// outside one.
// Only this crate's tests read it so far. Code that acts differently in the
// two modes reads the call's mode through this function.
#[cfg_attr(not(any(test, desktop_fixtures)), allow(dead_code))]
pub(crate) fn call_mode() -> Option<AppUse> {
    CALL_APP_USE.try_with(|mode| *mode).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn the_call_mode_is_set_only_inside_its_scope() {
        assert_eq!(call_mode(), None);
        assert_eq!(
            scope(AppUse::Foreground, async { call_mode() }).await,
            Some(AppUse::Foreground)
        );
        assert_eq!(call_mode(), None);
    }
}
