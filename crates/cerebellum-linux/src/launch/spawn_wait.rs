use super::{signal_kill, wait_for_status, ProcessControlError, SpawnError};
use std::io;
use std::time::{Duration, Instant};

enum ChildState {
    Unreaped,
    Reaped,
    OwnershipLost,
}

/// Tracks whether the first wait calls still own the child, before process
/// creation can return its PID and kernel start time.
pub(super) struct SpawnWait {
    pid: libc::pid_t,
    deadline: Option<Instant>,
    state: ChildState,
}

impl SpawnWait {
    pub(super) fn new(pid: libc::pid_t, deadline: Option<Instant>) -> Self {
        Self {
            pid,
            deadline,
            state: ChildState::Unreaped,
        }
    }

    pub(super) fn status(&mut self, options: libc::c_int) -> Result<libc::c_int, SpawnError> {
        let options = if self.deadline.is_some() {
            options | libc::WNOHANG
        } else {
            options
        };
        let mut status = 0;
        loop {
            if self
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
            {
                return Err(SpawnError::DeadlineExpired);
            }
            // SAFETY: status points to owned storage; this is our direct child.
            let observed = unsafe { libc::waitpid(self.pid, &mut status, options) };
            if observed == self.pid {
                if terminal(status) {
                    self.state = ChildState::Reaped;
                }
                return Ok(status);
            }
            if observed == 0 {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if error.raw_os_error() == Some(libc::ECHILD) {
                self.state = ChildState::OwnershipLost;
            }
            return Err(SpawnError::Wait(error.kind()));
        }
    }

    pub(super) fn terminate_and_reap(self) -> Result<(), SpawnError> {
        match self.state {
            // waitpid already consumed this child's exit. Never signal that PID again.
            ChildState::Reaped => Ok(()),
            ChildState::OwnershipLost => Err(SpawnError::TerminationUnproven),
            ChildState::Unreaped => {
                signal_kill(self.pid).map_err(|_| SpawnError::TerminationUnproven)?;
                reap_terminal(self.pid).map_err(|_| SpawnError::TerminationUnproven)
            }
        }
    }
}

pub(super) fn reap_terminal(pid: libc::pid_t) -> Result<(), ProcessControlError> {
    // waitpid can report a tracing stop even without WUNTRACED. Only an exit
    // or death by signal proves the child cannot touch its profile.
    while !terminal(wait_for_status(pid)?) {}
    Ok(())
}

fn terminal(status: libc::c_int) -> bool {
    libc::WIFEXITED(status) || libc::WIFSIGNALED(status)
}
