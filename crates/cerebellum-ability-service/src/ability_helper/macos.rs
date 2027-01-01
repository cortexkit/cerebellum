use super::{helper_directory, helper_requirement, Channel, HelperFuture, Launcher, Process};
use crate::ability_source::UnitKind;
use cerebellum_macos::{
    code_satisfies_requirement, current_process_leaf_sha1, process_executable_path,
    process_start_time_micros, spawn_barred_socket, terminate_exact_generation, ProcessGeneration,
    ReleasedChild, RequirementCheck, TerminationOutcome,
};
use std::{
    fmt::{Debug, Write},
    io,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{net::UnixStream, runtime::Handle, sync::oneshot, task::JoinHandle};

#[cfg(not(test))]
const SIGNING_LIMIT: Duration = Duration::from_secs(2);
// Unit tests verify a freshly signed test image while the whole suite runs
// in parallel, and the dynamic signature check alone has taken over 2 s on
// a loaded test Mac. No test depends on this limit expiring.
#[cfg(test)]
const SIGNING_LIMIT: Duration = Duration::from_secs(8);

/// Where the installed helper lies. The kernel's path of this process has every
/// link resolved, so a module started through `bin/` still finds its own app.
pub(crate) fn installed_directory(kind: UnitKind) -> Option<PathBuf> {
    let executable = process_executable_path(std::process::id()).ok()??;
    helper_directory(&executable, kind)
}

fn launch_error(error: impl Debug) -> io::Error {
    io::Error::other(format!("ability helper: {error:?}"))
}

#[derive(Clone, Default)]
pub(crate) struct AbilityHelperLauncher {
    #[cfg(test)]
    pub(super) fixture: super::macos_tests::Fixture,
}

impl AbilityHelperLauncher {
    fn expected_requirement(&self, kind: UnitKind) -> io::Result<String> {
        #[cfg(test)]
        if let Some(result) = &self.fixture.requirement {
            return result.clone().map_err(launch_error);
        }
        let leaf = current_process_leaf_sha1(SIGNING_LIMIT).map_err(launch_error)?;
        let mut requirement = format!(
            "{} and anchor apple generic and certificate leaf = H\"",
            helper_requirement(kind)
        );
        for byte in leaf {
            write!(requirement, "{byte:02x}").expect("writing to String cannot fail");
        }
        requirement.push('"');
        Ok(requirement)
    }

    fn spawn(
        &self,
        kind: UnitKind,
        path: &Path,
        result: &oneshot::Sender<io::Result<SocketProcess>>,
    ) -> io::Result<SocketProcess> {
        if result.is_closed() {
            return Err(launch_error("launch cancelled"));
        }
        if !path.is_absolute() {
            return Err(launch_error("helper path is not absolute"));
        }
        #[cfg(test)]
        let arguments = self.fixture.arguments.as_slice();
        #[cfg(not(test))]
        let arguments = &[];
        let (child, channel) = spawn_barred_socket(path, arguments).map_err(launch_error)?;
        let generation = child.generation();
        #[cfg(test)]
        self.fixture.suspended(path, &child);
        let verify = || {
            if result.is_closed() {
                return Err(launch_error("launch cancelled"));
            }
            let expected = self.expected_requirement(kind)?;
            match code_satisfies_requirement(generation.pid, &expected, SIGNING_LIMIT) {
                Ok(RequirementCheck::Satisfied) => {}
                other => return Err(launch_error(other)),
            }
            #[cfg(test)]
            let read_start_time = self.fixture.start_time.unwrap_or(process_start_time_micros);
            #[cfg(not(test))]
            let read_start_time = process_start_time_micros;
            if read_start_time(generation.pid) != Some(generation.start_time_micros) {
                return Err(launch_error(
                    "helper generation changed during verification",
                ));
            }
            channel.set_nonblocking(true)?;
            UnixStream::from_std(channel)
        };
        let channel = match verify() {
            Ok(channel) if !result.is_closed() => channel,
            rejected => {
                let error = rejected
                    .err()
                    .unwrap_or_else(|| launch_error("launch cancelled"));
                child.terminate_and_reap().map_err(launch_error)?;
                return Err(error);
            }
        };
        let child = child.release().map_err(launch_error)?;
        #[cfg(test)]
        self.fixture.releasing(generation);
        Ok(SocketProcess {
            generation,
            channel: Some(channel),
            child: Some(child),
            exited: false,
            reaping: None,
        })
    }
}

impl Launcher for AbilityHelperLauncher {
    fn start<'a>(
        &'a self,
        kind: UnitKind,
        path: &'a Path,
    ) -> HelperFuture<'a, io::Result<Box<dyn Process>>> {
        Box::pin(async move {
            let (send, receive) = oneshot::channel();
            let launcher = self.clone();
            let path = path.to_owned();
            tokio::task::spawn_blocking(move || {
                let result = launcher.spawn(kind, &path, &send);
                if let Err(Ok(process)) = send.send(result) {
                    process.cancel_launch();
                }
                #[cfg(test)]
                launcher.fixture.sent();
            });
            Ok(Box::new(receive.await.map_err(launch_error)??) as Box<dyn Process>)
        })
    }
}

struct SocketProcess {
    generation: ProcessGeneration,
    channel: Option<UnixStream>,
    child: Option<ReleasedChild>,
    exited: bool,
    reaping: Option<JoinHandle<io::Result<()>>>,
}

// A runtime can reject a blocking task during shutdown. Even in that case
// the queued closure must not drop a bare child on the calling thread.
struct ChildWait(Option<ReleasedChild>);

impl ChildWait {
    fn wait(mut self) -> io::Result<()> {
        self.0
            .take()
            .expect("wait owns the child")
            .wait()
            .map_err(launch_error)
    }
}

impl Drop for ChildWait {
    fn drop(&mut self) {
        if let Some(child) = self.0.take() {
            std::thread::spawn(move || child.wait());
        }
    }
}

impl SocketProcess {
    // The blocking launch task still owns a result that could not be sent.
    fn cancel_launch(mut self) {
        self.close_channel();
        let _ = self.kill();
        if let Some(child) = self.child.take() {
            self.exited = child.wait().is_ok();
        }
    }
}

impl Process for SocketProcess {
    fn channel(&mut self) -> &mut dyn Channel {
        self.channel.as_mut().expect("helper channel closed")
    }

    fn has_exited(&mut self) -> io::Result<bool> {
        if !self.exited {
            self.exited = if let Some(reaping) = &self.reaping {
                reaping.is_finished()
            } else {
                self.child
                    .as_mut()
                    .is_some_and(|child| child.try_wait_status().is_some())
            };
            if self.exited {
                // A successful try_wait already reaped the child. Never
                // schedule another wait on its now-reusable pid.
                drop(self.child.take());
            }
        }
        Ok(self.exited)
    }

    fn kill(&mut self) -> io::Result<()> {
        if !self.exited {
            terminate_exact_generation(self.generation).map_err(launch_error)?;
        }
        Ok(())
    }

    fn close_channel(&mut self) {
        drop(self.channel.take());
    }

    fn reap(&mut self) -> HelperFuture<'_, io::Result<()>> {
        Box::pin(async move {
            if self.exited {
                return Ok(());
            }
            if let Some(child) = self.child.take() {
                let wait = ChildWait(Some(child));
                self.reaping = Some(tokio::task::spawn_blocking(move || wait.wait()));
            }
            // Await by reference so cancellation leaves the running wait in
            // the process, where a later reap or exit check can find it.
            if let Some(reaping) = self.reaping.as_mut() {
                let result = reaping.await;
                self.reaping = None;
                if matches!(result, Ok(Ok(()))) {
                    self.exited = true;
                    return Ok(());
                }
            }
            // The wait failed or was already used up. That says nothing about
            // the helper, so count it as gone only if the kernel no longer has
            // this process. Otherwise it is signalled again.
            match terminate_exact_generation(self.generation).map_err(launch_error)? {
                TerminationOutcome::AlreadyGoneOrReplaced => {
                    self.exited = true;
                    Ok(())
                }
                TerminationOutcome::Signalled => Err(launch_error("helper exit not observed")),
            }
        })
    }
}

impl Drop for SocketProcess {
    fn drop(&mut self) {
        self.close_channel();
        let _ = self.kill();
        if let Some(child) = self.child.take() {
            let wait = ChildWait(Some(child));
            if let Ok(runtime) = Handle::try_current() {
                runtime.spawn_blocking(move || wait.wait());
            }
        }
        // Dropping a join handle does not stop its wait for the child.
    }
}
