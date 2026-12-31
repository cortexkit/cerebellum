//! Where an agent browser's crash reports are written.
//!
//! On macOS, Chrome starts its crash handler (`chrome_crashpad_handler`) before
//! it reads `--user-data-dir`, and it takes the handler's database from the
//! DEFAULT user-data directory: the person's own
//! `~/Library/Application Support/Google/Chrome/Crashpad`
//! (chrome/app/chrome_main_delegate.cc, chrome/common/chrome_paths.cc). A crash
//! of an agent browser would therefore write a minidump -- which holds page
//! memory from the agent's signed-in sessions -- into the person's folder, where
//! Time Machine backs it up and the person's own upload consent decides whether
//! it is sent to Google.
//!
//! The `BREAKPAD_DUMP_LOCATION` environment variable, read in
//! `ChromeCrashReporterClient::Create` (chrome/app/chrome_crash_reporter_client.cc)
//! before the handler starts, moves that database to the path it names. A fresh
//! database has uploads switched off, so the handler then reads uploads as
//! disabled from the database's own settings instead of from the person's. The
//! switches that sound as if they turn crash reporting off
//! (`--disable-crash-reporter`, `--disable-breakpad`,
//! `--disable-crashpad-for-testing`) are not read by Chrome on macOS, so none of
//! them is used.
//!
//! Every macOS launch therefore gets its own directory under the per-user
//! temporary directory, is refused unless Time Machine reports that directory
//! excluded from backup, and deletes it when the session ends. Directories a
//! previous process left behind are found by their fixed name prefix and
//! deleted at startup.
//!
//! Linux needs none of this: there the launch environment points
//! `XDG_CONFIG_HOME` into the agent's own profile directory, and Chromium derives
//! its crash database from that, so crash reports already stay inside the
//! profile the agent owns.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The environment variable Chrome reads to relocate its crash database.
pub const BREAKPAD_DUMP_LOCATION: &str = "BREAKPAD_DUMP_LOCATION";

/// Every crash-report directory this module creates is named with this prefix,
/// followed by `<pid>-<process start time in microseconds>-<sequence>` of the
/// process that created it. The prefix is how startup finds directories left
/// by a process that died; the pid and start time are how it tells a dead
/// creator from a live one, even when the pid has since been reused.
pub const CRASH_REPORTS_DIRECTORY_PREFIX: &str = "ck-cerebellum-crashpad-";

/// Why a launch was refused before its browser was spawned, because the crash
/// reports it could write had nowhere safe to go.
///
/// There is deliberately no fallback: without a relocated database Chrome
/// writes into the person's own folder, which is exactly what this exists to
/// prevent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrashReportRefusal {
    /// The per-user temporary directory could not be resolved, this process's
    /// own start time could not be read, or the directory could not be created.
    DirectoryUnavailable,
    /// Time Machine reported the directory as included in backups.
    BackedUp,
    /// `tmutil` did not answer before its deadline.
    ExclusionCheckTimedOut,
    /// `tmutil` could not be run, failed, or answered in a form not recognised.
    ExclusionCheckFailed,
}

impl CrashReportRefusal {
    pub const fn reason_code(self) -> &'static str {
        match self {
            Self::DirectoryUnavailable => "crash_reports_directory_unavailable",
            Self::BackedUp => "crash_reports_directory_backed_up",
            Self::ExclusionCheckTimedOut => "crash_reports_backup_check_timed_out",
            Self::ExclusionCheckFailed => "crash_reports_backup_check_failed",
        }
    }

    /// The launch refusal. No path is included: it names the per-user
    /// temporary directory, and the stage and reason are what a caller acts on.
    pub fn launch_refusal(self) -> serde_json::Value {
        serde_json::json!({
            "outcome": "internal_failure",
            "stage": "crash_reports_directory",
            "reason_code": self.reason_code(),
        })
    }
}

/// One launch's crash-report directory, deleted when the launch's session ends.
///
/// The session cleanup deletes it with [`Self::remove`], which reports failure
/// so the session records it. Dropping it without that call (a launch that
/// failed part-way) still deletes it; with no session to record a failure in,
/// the failure is counted in [`leftover_counts`], which the health reply
/// carries. The next startup's sweep retries the delete either way.
#[derive(Debug)]
pub struct CrashReportDirectory {
    path: PathBuf,
    removed: bool,
}

impl CrashReportDirectory {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Delete the directory and everything the crash handler wrote into it.
    /// A directory that is already gone counts as deleted.
    pub fn remove(mut self) -> io::Result<()> {
        self.removed = true;
        remove_directory(&self.path)
    }
}

impl Drop for CrashReportDirectory {
    fn drop(&mut self) {
        if self.removed {
            return;
        }
        self.removed = true;
        if remove_directory(&self.path).is_err() {
            DELETES_FAILED.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Crash-report directories deleted by startup sweeps, since this process
/// started.
static LEFTOVERS_REMOVED: AtomicU64 = AtomicU64::new(0);

/// Crash-report directories that could not be deleted outside a session's
/// cleanup, since this process started: by a startup sweep, or when a launch
/// that failed part-way dropped its directory.
static DELETES_FAILED: AtomicU64 = AtomicU64::new(0);

/// What [`leftover_counts`] reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CrashReportLeftovers {
    /// Directories left by earlier processes that a startup sweep deleted.
    pub removed: u64,
    /// Deletes that failed with no session to report them: in a startup
    /// sweep, on a failed launch, or when the temporary directory could not
    /// be resolved for a sweep at all.
    pub failed: u64,
}

/// The counts the health reply carries as `crashReportLeftovers`.
///
/// Kept in counters rather than printed because the module writes nothing to
/// its standard streams: the daemon captures them into a file under the
/// backed-up data home, and that file's size staying constant is how a
/// shipped path is checked for printing. The counters are process-wide
/// because every directory lives in one per-user temporary directory, and
/// reading them never waits, so the insulated health lane may read them.
pub fn leftover_counts() -> CrashReportLeftovers {
    CrashReportLeftovers {
        removed: LEFTOVERS_REMOVED.load(Ordering::Relaxed),
        failed: DELETES_FAILED.load(Ordering::Relaxed),
    }
}

fn remove_directory(path: &Path) -> io::Result<()> {
    match std::fs::remove_dir_all(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    /// How long `tmutil isexcluded` may take before the launch is refused.
    ///
    /// A healthy answer takes milliseconds. The bound exists because the check
    /// is a subprocess whose latency is not ours, on the launch path: an
    /// unbounded wait on it would hang the launch, and a refusal that arrives
    /// is worth more than an answer that never does.
    pub const EXCLUSION_CHECK_DEADLINE: Duration = Duration::from_secs(5);

    const EXCLUSION_CHECK_POLL_INTERVAL: Duration = Duration::from_millis(10);

    /// Builds the command that asks whether a path is excluded from backup.
    ///
    /// Production asks `tmutil`; a test substitutes a command with a known
    /// answer or one that never answers, so the parsing and the deadline are
    /// exercised without depending on this machine's backup configuration.
    pub trait BackupExclusionQuery {
        fn command(&self, path: &Path) -> Command;
    }

    /// `tmutil isexcluded <path>`, which prints `[Excluded]` or `[Included]`
    /// followed by the path.
    pub struct Tmutil;

    impl BackupExclusionQuery for Tmutil {
        fn command(&self, path: &Path) -> Command {
            let mut command = Command::new("/usr/bin/tmutil");
            command.arg("isexcluded").arg(path);
            command
        }
    }

    impl CrashReportDirectory {
        /// Create this launch's directory under the per-user temporary
        /// directory and confirm with `tmutil` that it is excluded from backup.
        pub fn create() -> Result<Self, CrashReportRefusal> {
            Self::create_with(&Tmutil, EXCLUSION_CHECK_DEADLINE)
        }

        /// [`Self::create`] with the exclusion query and its deadline supplied.
        pub fn create_with(
            query: &dyn BackupExclusionQuery,
            deadline: Duration,
        ) -> Result<Self, CrashReportRefusal> {
            Self::create_bounded(query, deadline, None)
        }

        /// The query gets its own limit, but directory creation also spends
        /// time from the launch budget. Never start a fresh budget after it.
        pub(crate) fn create_bounded(
            query: &dyn BackupExclusionQuery,
            query_limit: Duration,
            launch_deadline: Option<Instant>,
        ) -> Result<Self, CrashReportRefusal> {
            static SEQUENCE: AtomicU64 = AtomicU64::new(0);
            let parent =
                crash_reports_parent().map_err(|_| CrashReportRefusal::DirectoryUnavailable)?;
            let (pid, start_time_micros) =
                own_generation().ok_or(CrashReportRefusal::DirectoryUnavailable)?;
            let path = parent.join(format!(
                "{CRASH_REPORTS_DIRECTORY_PREFIX}{pid}-{start_time_micros}-{}",
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            // `create`, not `create_dir_all`: a name that already exists is an
            // error rather than a directory shared with whoever made it.
            // Owner-only, because a minidump holds page memory from the agent's
            // signed-in sessions.
            cerebellum_core::private_fs::create_dir(&path)
                .map_err(|_| CrashReportRefusal::DirectoryUnavailable)?;
            let directory = Self {
                path,
                removed: false,
            };
            // Checked on the directory itself, after it exists and before the
            // browser can write anything into it. On refusal it is dropped,
            // which deletes it.
            let end = Instant::now() + query_limit;
            let deadline = launch_deadline.map_or(end, |launch| launch.min(end));
            check_excluded_until(query, directory.path(), deadline)?;
            Ok(directory)
        }
    }

    /// The per-user temporary directory, resolved through symlinks.
    ///
    /// Resolved because on macOS it sits behind the `/var` -> `/private/var`
    /// symlink and Chrome reports the resolved path, so an unresolved one would
    /// not match what the crash handler is given.
    pub fn crash_reports_parent() -> io::Result<PathBuf> {
        std::env::temp_dir().canonicalize()
    }

    fn own_generation() -> Option<(u32, u64)> {
        let pid = std::process::id();
        match cerebellum_macos::process_start_time(pid) {
            cerebellum_macos::ProcessStartTime::Started(start) => Some((pid, start)),
            _ => None,
        }
    }

    /// Ask `query` whether `path` is excluded from backup, within `deadline`.
    ///
    /// Only an explicit `[Excluded]` answer admits the launch. On expiry the
    /// child is killed and not waited for, as the executable identity check
    /// does with its verifier: a process that does not answer may not answer a
    /// signal either, and waiting to reap it would bring the hang back.
    pub fn check_excluded_from_backup(
        query: &dyn BackupExclusionQuery,
        path: &Path,
        deadline: Duration,
    ) -> Result<(), CrashReportRefusal> {
        check_excluded_until(query, path, Instant::now() + deadline)
    }

    fn check_excluded_until(
        query: &dyn BackupExclusionQuery,
        path: &Path,
        deadline: Instant,
    ) -> Result<(), CrashReportRefusal> {
        if Instant::now() >= deadline {
            return Err(CrashReportRefusal::ExclusionCheckTimedOut);
        }
        let mut command = query.command(path);
        cerebellum_core::launch_nonce::without_launch_nonce(&mut command)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if Instant::now() >= deadline {
            return Err(CrashReportRefusal::ExclusionCheckTimedOut);
        }
        let mut child = command
            .spawn()
            .map_err(|_| CrashReportRefusal::ExclusionCheckFailed)?;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        let _ = child.kill();
                        std::thread::sleep(EXCLUSION_CHECK_POLL_INTERVAL);
                        let _ = child.try_wait();
                        return Err(CrashReportRefusal::ExclusionCheckTimedOut);
                    }
                    std::thread::sleep(remaining.min(EXCLUSION_CHECK_POLL_INTERVAL));
                }
                Err(_) => return Err(CrashReportRefusal::ExclusionCheckFailed),
            }
        }
        let output = child
            .wait_with_output()
            .map_err(|_| CrashReportRefusal::ExclusionCheckFailed)?;
        if Instant::now() >= deadline {
            return Err(CrashReportRefusal::ExclusionCheckTimedOut);
        }
        if !output.status.success() {
            return Err(CrashReportRefusal::ExclusionCheckFailed);
        }
        let answer = String::from_utf8_lossy(&output.stdout);
        let answer = answer.trim_start();
        if answer.starts_with("[Excluded]") {
            Ok(())
        } else if answer.starts_with("[Included]") {
            Err(CrashReportRefusal::BackedUp)
        } else {
            Err(CrashReportRefusal::ExclusionCheckFailed)
        }
    }

    /// What a startup sweep did.
    #[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
    pub struct LeftoverSweep {
        pub removed: usize,
        /// Directories left by a dead process that could not be deleted.
        pub failed: usize,
    }

    /// Delete the crash-report directories that processes no longer running
    /// left under the per-user temporary directory, and count the result in
    /// [`leftover_counts`].
    ///
    /// A directory whose creator is still running is kept: another module
    /// process on this machine may be running a browser that writes to it.
    pub fn remove_leftover_directories() -> LeftoverSweep {
        let Ok(parent) = crash_reports_parent() else {
            // Counted as one failure: nothing was looked for, so any leftover
            // stays, and a person reading the health reply should know.
            DELETES_FAILED.fetch_add(1, Ordering::Relaxed);
            return LeftoverSweep::default();
        };
        sweep_leftover_directories_in(&parent, creator_is_running)
    }

    /// [`remove_leftover_directories_in`], with its result counted in
    /// [`leftover_counts`] the way the startup sweep counts it.
    pub fn sweep_leftover_directories_in(
        parent: &Path,
        creator_is_live: impl Fn(u32, u64) -> bool,
    ) -> LeftoverSweep {
        let sweep = remove_leftover_directories_in(parent, creator_is_live);
        LEFTOVERS_REMOVED.fetch_add(sweep.removed as u64, Ordering::Relaxed);
        DELETES_FAILED.fetch_add(sweep.failed as u64, Ordering::Relaxed);
        sweep
    }

    /// [`remove_leftover_directories`] over `parent`, with the liveness of a
    /// creator (pid, start time) answered by `creator_is_live`.
    ///
    /// A name with the prefix whose suffix does not parse is deleted too:
    /// nothing this module creates has that shape, so no running process of
    /// ours can own it.
    pub fn remove_leftover_directories_in(
        parent: &Path,
        creator_is_live: impl Fn(u32, u64) -> bool,
    ) -> LeftoverSweep {
        let mut sweep = LeftoverSweep::default();
        let Ok(entries) = std::fs::read_dir(parent) else {
            return sweep;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(suffix) = name
                .to_str()
                .and_then(|name| name.strip_prefix(CRASH_REPORTS_DIRECTORY_PREFIX))
            else {
                continue;
            };
            // Only real directories: a symlink or a file with this name was not
            // made by this module, and following a symlink could delete
            // something elsewhere.
            if !entry.file_type().is_ok_and(|file_type| file_type.is_dir()) {
                continue;
            }
            if parse_creator(suffix).is_some_and(|(pid, start)| creator_is_live(pid, start)) {
                continue;
            }
            match remove_directory(&entry.path()) {
                Ok(()) => sweep.removed += 1,
                Err(_) => sweep.failed += 1,
            }
        }
        sweep
    }

    /// Whether the process that created a directory is still running.
    ///
    /// Anything but a confirmed different or missing process counts as
    /// running, so a directory is never deleted on an unreadable answer.
    fn creator_is_running(pid: u32, start_time_micros: u64) -> bool {
        match cerebellum_macos::process_start_time(pid) {
            cerebellum_macos::ProcessStartTime::Started(start) => start == start_time_micros,
            cerebellum_macos::ProcessStartTime::NoSuchProcess => false,
            _ => true,
        }
    }

    fn parse_creator(suffix: &str) -> Option<(u32, u64)> {
        let mut parts = suffix.split('-');
        let pid = parts.next()?.parse().ok()?;
        let start = parts.next()?.parse().ok()?;
        parts.next()?.parse::<u64>().ok()?;
        parts.next().is_none().then_some((pid, start))
    }

    /// Stand-ins for `tmutil`, shared with the launch service's tests.
    #[cfg(any(test, browser_fixtures))]
    pub(crate) mod test_support {
        use super::*;
        use std::sync::Mutex;

        /// Answers with a fixed shell script, which receives the queried path
        /// as `$0`, and remembers the last path it was asked about.
        pub struct ScriptedQuery {
            script: &'static str,
            pub asked: Mutex<Option<PathBuf>>,
        }

        impl ScriptedQuery {
            pub(crate) fn new(script: &'static str) -> Self {
                Self {
                    script,
                    asked: Mutex::new(None),
                }
            }

            /// What `tmutil isexcluded` prints for an excluded path.
            pub fn excluded() -> Self {
                Self::new(r#"printf '[Excluded]    %s\n' "$0""#)
            }

            /// What `tmutil isexcluded` prints for a path that is backed up.
            pub fn included() -> Self {
                Self::new(r#"printf '[Included]    %s\n' "$0""#)
            }

            /// A query that never answers.
            #[cfg(test)]
            pub(crate) fn silent() -> Self {
                Self::new("exec /bin/sleep 600")
            }
        }

        impl BackupExclusionQuery for ScriptedQuery {
            fn command(&self, path: &Path) -> Command {
                *self.asked.lock().unwrap() = Some(path.to_path_buf());
                let mut command = Command::new("/bin/sh");
                command.arg("-c").arg(self.script).arg(path);
                command
            }
        }

        /// A directory created the way a launch creates one, with the backup
        /// check answered "excluded" whatever this machine's configuration.
        #[cfg(test)]
        pub(crate) fn excluded_directory() -> CrashReportDirectory {
            CrashReportDirectory::create_with(&ScriptedQuery::excluded(), EXCLUSION_CHECK_DEADLINE)
                .expect("create a crash-report directory")
        }
    }

    #[cfg(test)]
    mod tests {
        use super::test_support::{excluded_directory, ScriptedQuery};
        use super::*;
        use crate::test_support::HANG_GUARD;
        use std::os::unix::fs::PermissionsExt;

        /// A private directory for one test, removed when the test ends.
        struct TestParent(PathBuf);

        impl TestParent {
            fn new(label: &str) -> Self {
                let path = std::env::temp_dir().join(format!(
                    "ck-crash-reports-test-{label}-{}-{}",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .expect("clock")
                        .as_nanos()
                ));
                std::fs::create_dir(&path).expect("create test parent");
                Self(path)
            }
        }

        impl Drop for TestParent {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        fn own_start_time() -> u64 {
            own_generation().expect("this process's start time").1
        }

        #[test]
        fn an_excluded_answer_admits_the_directory() {
            let parent = TestParent::new("excluded");
            assert_eq!(
                check_excluded_from_backup(
                    &ScriptedQuery::excluded(),
                    &parent.0,
                    EXCLUSION_CHECK_DEADLINE
                ),
                Ok(())
            );
        }

        #[test]
        fn a_backed_up_directory_is_refused() {
            let parent = TestParent::new("included");
            assert_eq!(
                check_excluded_from_backup(
                    &ScriptedQuery::included(),
                    &parent.0,
                    EXCLUSION_CHECK_DEADLINE
                ),
                Err(CrashReportRefusal::BackedUp)
            );
        }

        #[test]
        fn a_spent_launch_budget_starts_no_backup_query() {
            let query = ScriptedQuery::excluded();
            let result = CrashReportDirectory::create_with(&query, Duration::ZERO);
            assert!(
                query.asked.lock().unwrap().is_none(),
                "the backup command was prepared after the launch budget expired"
            );
            assert_eq!(
                result.map(drop),
                Err(CrashReportRefusal::ExclusionCheckTimedOut)
            );
        }

        #[test]
        fn the_query_limit_cannot_extend_the_launch_deadline() {
            let query = ScriptedQuery::excluded();
            let result = CrashReportDirectory::create_bounded(
                &query,
                EXCLUSION_CHECK_DEADLINE,
                Some(Instant::now()),
            );
            assert!(query.asked.lock().unwrap().is_none());
            assert_eq!(
                result.map(drop),
                Err(CrashReportRefusal::ExclusionCheckTimedOut)
            );
        }

        #[test]
        fn a_backup_check_that_does_not_answer_in_time_is_refused_at_its_deadline() {
            // The fake query sleeps 600s (10x HANG_GUARD), so a disabled
            // 200ms production deadline cannot pass by waiting for its natural exit.
            let parent = TestParent::new("silent");
            let path = parent.0.clone();
            let query = ScriptedQuery::silent();
            let (completed, result) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let refusal = check_excluded_from_backup(&query, &path, Duration::from_millis(200));
                let _ = completed.send(refusal);
            });
            let refusal = result
                .recv_timeout(HANG_GUARD)
                .expect("the bounded backup check did not return before HANG_GUARD");
            assert_eq!(refusal, Err(CrashReportRefusal::ExclusionCheckTimedOut));
        }

        #[test]
        fn a_failed_or_unrecognised_answer_is_refused() {
            let parent = TestParent::new("unrecognised");
            for script in ["exit 1", "echo 'something else'", "true"] {
                assert_eq!(
                    check_excluded_from_backup(
                        &ScriptedQuery::new(script),
                        &parent.0,
                        EXCLUSION_CHECK_DEADLINE
                    ),
                    Err(CrashReportRefusal::ExclusionCheckFailed),
                    "{script}"
                );
            }
        }

        #[test]
        fn a_refused_directory_is_deleted_before_the_refusal_returns() {
            for (query, refusal) in [
                (ScriptedQuery::included(), CrashReportRefusal::BackedUp),
                (
                    ScriptedQuery::silent(),
                    CrashReportRefusal::ExclusionCheckTimedOut,
                ),
            ] {
                let result = CrashReportDirectory::create_with(&query, Duration::from_millis(200));
                assert_eq!(result.map(|_| ()), Err(refusal));
                let asked = query.asked.lock().unwrap().clone().expect("the query ran");
                assert!(
                    !asked.exists(),
                    "{} was left behind after a refusal",
                    asked.display()
                );
            }
        }

        #[test]
        fn a_launch_directory_is_owner_only_and_checked_before_it_is_returned() {
            let query = ScriptedQuery::excluded();
            let directory = CrashReportDirectory::create_with(&query, EXCLUSION_CHECK_DEADLINE)
                .expect("create a crash-report directory");
            assert_eq!(
                query.asked.lock().unwrap().as_deref(),
                Some(directory.path()),
                "the backup check must ask about the directory itself"
            );
            let mode = std::fs::metadata(directory.path())
                .expect("directory metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
            let path = directory.path().to_path_buf();
            directory.remove().expect("remove the directory");
            assert!(!path.exists());
        }

        #[test]
        fn a_launch_directory_names_its_creator_so_a_sweep_keeps_it_while_this_process_runs() {
            let directory = excluded_directory();
            let name = directory
                .path()
                .file_name()
                .and_then(|name| name.to_str())
                .expect("a UTF-8 name")
                .to_string();
            let suffix = name
                .strip_prefix(CRASH_REPORTS_DIRECTORY_PREFIX)
                .expect("the fixed prefix");
            let (pid, start) = parse_creator(suffix).expect("a parseable creator");
            assert_eq!((pid, start), (std::process::id(), own_start_time()));
            assert!(creator_is_running(pid, start));
        }

        #[test]
        fn startup_sweep_removes_a_directory_left_by_a_process_that_is_gone() {
            let parent = TestParent::new("sweep");
            let pid = std::process::id();
            let start = own_start_time();
            // The same pid with a different start time is how a leftover from
            // an earlier process looks once its pid has been reused.
            let leftover = parent.0.join(format!(
                "{CRASH_REPORTS_DIRECTORY_PREFIX}{pid}-{}-0",
                start + 1
            ));
            std::fs::create_dir(&leftover).expect("plant leftover");
            std::fs::write(leftover.join("minidump"), b"page memory").expect("plant report");
            let unparseable = parent
                .0
                .join(format!("{CRASH_REPORTS_DIRECTORY_PREFIX}not-a-creator"));
            std::fs::create_dir(&unparseable).expect("plant unparseable leftover");
            let live = parent
                .0
                .join(format!("{CRASH_REPORTS_DIRECTORY_PREFIX}{pid}-{start}-0"));
            std::fs::create_dir(&live).expect("plant live directory");
            let unrelated = parent.0.join("someone-elses-directory");
            std::fs::create_dir(&unrelated).expect("plant unrelated directory");
            let elsewhere = TestParent::new("sweep-link-target");
            let link = parent.0.join(format!(
                "{CRASH_REPORTS_DIRECTORY_PREFIX}{pid}-{}-1",
                start + 1
            ));
            std::os::unix::fs::symlink(&elsewhere.0, &link).expect("plant symlink");

            let sweep = remove_leftover_directories_in(&parent.0, creator_is_running);

            assert_eq!(
                sweep,
                LeftoverSweep {
                    removed: 2,
                    failed: 0
                }
            );
            assert!(!leftover.exists(), "the leftover directory survived");
            assert!(!unparseable.exists(), "the unparseable leftover survived");
            assert!(live.is_dir(), "a running process's directory was deleted");
            assert!(
                unrelated.is_dir(),
                "a directory without the prefix was deleted"
            );
            assert!(elsewhere.0.is_dir(), "a symlink was followed");
        }

        /// A launch that fails part-way drops its directory with no session
        /// to report a failed delete in, so the failure is counted for the
        /// health reply. Other tests in this process may count too, and only
        /// ever upward, so the check is that this drop added at least one.
        #[test]
        fn a_dropped_directory_that_cannot_be_deleted_is_counted() {
            let directory = excluded_directory();
            let path = directory.path().to_path_buf();
            std::fs::write(path.join("minidump"), b"page memory").expect("write a report");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o500))
                .expect("make the directory unwritable");
            let before = leftover_counts().failed;

            drop(directory);

            let after = leftover_counts().failed;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
                .expect("restore permissions");
            std::fs::remove_dir_all(&path).expect("remove the fixture directory");
            assert!(after > before, "the failed delete was not counted");
        }

        #[test]
        fn startup_sweep_counts_a_leftover_it_could_not_delete() {
            let parent = TestParent::new("sweep-failure");
            let leftover = parent
                .0
                .join(format!("{CRASH_REPORTS_DIRECTORY_PREFIX}1-1-0"));
            std::fs::create_dir(&leftover).expect("plant leftover");
            std::fs::write(leftover.join("minidump"), b"page memory").expect("plant report");
            // Without write permission on the leftover, its contents cannot
            // be unlinked, so the delete fails.
            std::fs::set_permissions(&leftover, std::fs::Permissions::from_mode(0o500))
                .expect("make leftover unwritable");

            let sweep = remove_leftover_directories_in(&parent.0, |_, _| false);
            std::fs::set_permissions(&leftover, std::fs::Permissions::from_mode(0o700))
                .expect("restore leftover permissions");

            assert_eq!(
                sweep,
                LeftoverSweep {
                    removed: 0,
                    failed: 1
                }
            );
        }
    }
}
