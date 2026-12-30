use std::time::{Duration, Instant};

use objc2::msg_send;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::{NSArray, NSString};

use super::events_open;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessError {
    EventsClosed,
    Expired,
    NotRunning,
    SeveralCopies,
    LookupFailed,
    SignatureRefused,
    IdentityChanged,
}

/// One verified process generation. A fresh lookup can confirm this generation
/// but cannot replace it with a different process or rerun its signature check.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct RunningProcess {
    bundle: &'static str,
    pid: i32,
    started: u64,
}

impl RunningProcess {
    pub(crate) fn verified(
        bundle: &'static str,
        requirement: &str,
        deadline: Instant,
    ) -> Result<Self, ProcessError> {
        if !events_open() {
            return Err(ProcessError::EventsClosed);
        }
        if Instant::now() >= deadline {
            return Err(ProcessError::Expired);
        }
        let pid = running_pid(bundle)?;
        let started =
            crate::process_start_time_micros(pid as u32).ok_or(ProcessError::IdentityChanged)?;
        let timeout = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(1));
        if timeout.is_zero() {
            return Err(ProcessError::Expired);
        }
        if !matches!(
            crate::code_satisfies_requirement(pid as u32, requirement, timeout),
            Ok(crate::RequirementCheck::Satisfied)
        ) {
            return Err(ProcessError::SignatureRefused);
        }
        let process = Self {
            bundle,
            pid,
            started,
        };
        process.same_process()?;
        Ok(process)
    }

    pub(crate) fn pid(&self) -> i32 {
        self.pid
    }

    pub(crate) fn started(&self) -> u64 {
        self.started
    }

    pub(crate) fn same_process(&self) -> Result<(), ProcessError> {
        if running_pid(self.bundle).ok() != Some(self.pid)
            || crate::process_start_time_micros(self.pid as u32) != Some(self.started)
        {
            return Err(ProcessError::IdentityChanged);
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn fixture(bundle: &'static str, pid: i32, started: u64) -> Self {
        Self {
            bundle,
            pid,
            started,
        }
    }
}

fn running_pid(bundle: &str) -> Result<i32, ProcessError> {
    autoreleasepool(|_| {
        let class = AnyClass::get(c"NSRunningApplication").ok_or(ProcessError::LookupFailed)?;
        let bundle = NSString::from_str(bundle);
        // SAFETY: documented class query for running processes only. The class,
        // string, and retained result live through the following reads.
        let apps: Retained<NSArray<AnyObject>> =
            unsafe { msg_send![class, runningApplicationsWithBundleIdentifier: &*bundle] };
        let count: usize = unsafe { msg_send![&*apps, count] };
        match count {
            0 => Err(ProcessError::NotRunning),
            1 => {
                // SAFETY: the retained immutable array has exactly one NSRunningApplication.
                let app: Retained<AnyObject> = unsafe { msg_send![&*apps, objectAtIndex: 0usize] };
                let pid: i32 = unsafe { msg_send![&*app, processIdentifier] };
                if pid > 0 {
                    Ok(pid)
                } else {
                    Err(ProcessError::LookupFailed)
                }
            }
            _ => Err(ProcessError::SeveralCopies),
        }
    })
}
