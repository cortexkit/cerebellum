mod eds;
mod fixtures;
mod wire;

use std::{
    env, fs,
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{SystemTime, UNIX_EPOCH},
};

const ROOT: &str = "/tmp/cereb-desk";
type Check = Result<(), &'static str>;

fn private_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|md| {
        md.is_dir()
            && md.uid() == rustix::process::geteuid().as_raw()
            && md.mode() & 0o7777 == 0o700
    }) && path.canonicalize().is_ok_and(|real| real == path)
}

fn approved() -> bool {
    let root = Path::new(ROOT);
    env::args_os().skip(1).eq(["--approve-desk-probe"])
        && env::var("CK_DESK_PROBE_APPROVED").as_deref() == Ok("1")
        && env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .is_some_and(|path| {
                path != root && path.starts_with(root) && private_dir(root) && private_dir(&path)
            })
        && env::var("XDG_CURRENT_DESKTOP")
            .is_ok_and(|names| names.split(':').any(|name| name == "GNOME"))
        && env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some_and(|address| !address.is_empty())
}

fn row(name: &str, check: Check) -> String {
    match check {
        Ok(()) => format!("PASS {name}\n"),
        Err(reason) => format!("FAIL {name}: {reason}\n"),
    }
}

struct Report {
    file: fs::File,
    passed: bool,
}

impl Report {
    fn write(&mut self, name: &str, check: Check) {
        // A log failure must never unwind past EDS cleanup or count as success.
        let line = row(name, check);
        let written = self
            .file
            .write_all(line.as_bytes())
            .and_then(|()| self.file.flush());
        self.passed &= check.is_ok() && written.is_ok();
    }
}

pub fn main() -> ExitCode {
    if !approved() {
        return ExitCode::from(2);
    }
    let Ok(since_epoch) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return ExitCode::FAILURE;
    };
    let run = format!("{}-{}", std::process::id(), since_epoch.as_nanos());
    let log = Path::new(ROOT).join(format!("run-linux-abilities-{run}.log"));
    let Ok(file) = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(log)
    else {
        return ExitCode::FAILURE;
    };
    let mut report = Report { file, passed: true };
    let interrupted = Arc::new(AtomicBool::new(false));
    for sig in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        if signal_hook::flag::register(sig, interrupted.clone()).is_err() {
            report.write(
                "cleanup",
                Err("could not install stop handler; no sources created"),
            );
            return ExitCode::FAILURE;
        }
    }
    // Rust's default hook can write probe internals to the terminal. Record a
    // scrubbed failure in the private log instead and let the cleanup run.
    panic::set_hook(Box::new(|_| {}));
    let ids = fixtures::FAMILIES.map(|kind| format!("ck-scratch-{run}-{}", kind.suffix));
    let mut cleanup = eds::Cleanup::new(ids);
    let completed = panic::catch_unwind(AssertUnwindSafe(|| {
        let result = check(&mut cleanup, &mut report, &interrupted);
        if let Err(reason) = result {
            report.write("setup", Err(reason));
            for kind in fixtures::FAMILIES {
                report.write(kind.label, Err("not run"));
            }
            report.write("unpicked source", Err("not run"));
        }
    }));
    if completed.is_err() {
        report.write("probe", Err("panic"));
    }
    if interrupted.load(Ordering::SeqCst) {
        report.write("probe", Err("interrupted"));
    }
    report.write("cleanup (no scratch sources remain)", cleanup.finish());
    if report.passed && !interrupted.load(Ordering::SeqCst) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn check(cleanup: &mut eds::Cleanup, report: &mut Report, interrupted: &AtomicBool) -> Check {
    ensure_running(interrupted)?;
    cleanup.seed()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|_| "could not start runtime")?;
    runtime.block_on(wire::check_all(cleanup.ids(), report, interrupted));
    Ok(())
}

fn ensure_running(interrupted: &AtomicBool) -> Check {
    if interrupted.load(Ordering::SeqCst) {
        Err("interrupted")
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pass_and_fail_are_single_rows() {
        assert_eq!(row("Calendar", Ok(())), "PASS Calendar\n");
        assert_eq!(row("Calendar", Err("refused")), "FAIL Calendar: refused\n");
    }
}
