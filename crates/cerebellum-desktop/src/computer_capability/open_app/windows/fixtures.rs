use super::daemon_resume_gate;
use crate::computer_capability::RunningComputerPlane;
use cerebellum_computer::app_state::source::{
    OpenAppError, OpenedApp, WindowsLaunchGate, WindowsResumeFailure,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

#[derive(Clone, Copy, Debug)]
pub enum WorkerResult {
    Negative,
    Disconnected,
    ImageRefused,
    ImageExitUnconfirmed,
    NotResumed,
    AlreadyRunnable,
    Unwound,
    NoWindow,
}

pub fn script_daemon_launch(
    plane: &RunningComputerPlane,
    case: WorkerResult,
    creates_worker: Arc<AtomicUsize>,
    native_worker: Arc<AtomicUsize>,
) {
    use WorkerResult::*;
    *plane.launch_script.lock().unwrap() = Some(Box::new(move |attempt, evidence| {
        let (_, cleanup) = attempt.handoff(
            || Some(()),
            |(), cleanup| {
                cleanup.commit()?;
                creates_worker.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        )?;
        let ((), cleanup) = cleanup.receive(|_| match case {
            Negative => Ok(None),
            Disconnected => Err(std::sync::mpsc::RecvTimeoutError::Disconnected),
            _ => Ok(Some(())),
        })?;
        let gate = daemon_resume_gate(&cleanup, evidence);
        let finish_cleanup = cleanup.into_cleanup();
        if matches!(case, ImageRefused | ImageExitUnconfirmed) {
            gate.refuse_image();
            finish_cleanup(matches!(case, ImageRefused));
            return Err(OpenAppError::IdentityMismatch);
        }
        let result = gate.resume(&mut || {
            native_worker.fetch_add(1, Ordering::SeqCst);
            match case {
                NotResumed => Err(WindowsResumeFailure::NotResumed),
                AlreadyRunnable | Unwound | NoWindow => {
                    gate.note_possible_resume();
                    assert!(
                        !matches!(case, Unwound),
                        "worker unwound after native success"
                    );
                    if matches!(case, AlreadyRunnable) {
                        Err(WindowsResumeFailure::AlreadyRunnable)
                    } else {
                        Ok(())
                    }
                }
                _ => panic!("a launch refusal reached native resume"),
            }
        });
        match result {
            Some(Ok(())) => Ok(OpenedApp {
                pid: 42,
                already_running: false,
                has_window: false,
                frontmost: false,
                process_started_ms: 3,
                first_window_ms: None,
                windows_process_generation: None,
            }),
            Some(Err(WindowsResumeFailure::AlreadyRunnable)) => {
                Err(OpenAppError::ResumeOutcomeUnknown)
            }
            Some(Err(WindowsResumeFailure::NotResumed)) => {
                finish_cleanup(true);
                Err(OpenAppError::ResumeFailed)
            }
            None => Err(gate.resume_refusal()),
        }
    }));
}

pub fn script_refused_launch(plane: &RunningComputerPlane, launches: Arc<AtomicUsize>) {
    *plane.launch_script.lock().unwrap() = Some(Box::new(move |_, _| {
        launches.fetch_add(1, Ordering::SeqCst);
        Err(OpenAppError::Failed)
    }));
}

pub fn script_lost_program(
    plane: &RunningComputerPlane,
    lose_signature: impl FnOnce() + Send + 'static,
) {
    *plane.launch_script.lock().unwrap() = Some(Box::new(move |attempt, evidence| {
        let (_, cleanup) = attempt.handoff(|| Some(()), |(), cleanup| cleanup.commit())?;
        let ((), cleanup) = cleanup.receive(|_| Ok(Some(())))?;
        let gate = daemon_resume_gate(&cleanup, evidence);
        let finish_cleanup = cleanup.into_cleanup();
        lose_signature();
        let resumed = gate.resume(&mut || panic!("an unread program was resumed"));
        assert!(resumed.is_none());
        finish_cleanup(true);
        Err(gate.resume_refusal())
    }));
}

pub fn script_unexpected_launch(plane: &RunningComputerPlane) {
    *plane.launch_script.lock().unwrap() =
        Some(Box::new(|_, _| panic!("launch called after denial")));
}
