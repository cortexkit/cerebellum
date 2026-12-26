use super::*;
use cerebellum_bridge_protocol::{linux, HostParentAttestation, LinuxBrowser};
use std::os::unix::process::CommandExt;

const CHILD: &str = "linux::fixture_entry";

#[path = "linux_diagnostics.rs"]
pub(crate) mod diagnostics;
#[path = "linux_refusals.rs"]
mod refusals;

#[test]
#[ignore = "helper: subprocess entry point"]
fn fixture_entry() {
    let root = PathBuf::from(std::env::var_os("CK_IMAGE_TEST_ROOT").unwrap());
    wait_for("the expected parent image", || {
        root.join("begin").exists().then_some(())
    });
    match linux::attest_parent(&PeerTrust::for_build(|| ())) {
        Ok(evidence) => fs::write(
            root.join("attestation"),
            serde_json::to_vec(evidence.attestation()).unwrap(),
        )
        .unwrap(),
        Err(error) => {
            fs::write(root.join("refused"), error.to_string()).unwrap();
        }
    }
}

struct Browser(Running);

impl Drop for Browser {
    fn drop(&mut self) {
        // The fixture created this process group and owns all its descendants.
        unsafe { libc::kill(-(self.0 .0.id() as libc::pid_t), libc::SIGKILL) };
    }
}

struct Fixture {
    browser: Browser,
    scratch: Scratch,
}

impl Fixture {
    fn new(image: &Path, args: &[String]) -> Self {
        Self::start(image, args, false)
    }

    fn start(image: &Path, args: &[String], stop_on_exec: bool) -> Self {
        let scratch = Scratch::new();
        let test = std::env::current_exe().unwrap();
        let probe = scratch.join("probe");
        sign_copy(&test, &probe, "host");
        // Exec changes the executable while preserving the probe's actual
        // parent PID. The supervisor releases the probe only after exec.
        let mut command = Command::new("/usr/bin/python3");
        command
            .args([
                "-c",
                r#"
import os, subprocess, sys
subprocess.Popen([sys.argv[1], '--exact', sys.argv[2], '--ignored', '--nocapture'])
os.execv(sys.argv[3], sys.argv[3:])
"#,
            ])
            .arg(probe)
            .arg(CHILD)
            .arg(image)
            .args(args)
            .env("CK_IMAGE_TEST_ROOT", &scratch.0)
            .env("HOME", &scratch.0)
            .env("XDG_CONFIG_HOME", scratch.join("config"))
            .env("XDG_CACHE_HOME", scratch.join("cache"))
            .env("XDG_DATA_HOME", scratch.join("data"))
            .current_dir(&scratch.0)
            .process_group(0);
        // Cargo supplies LD_LIBRARY_PATH to the test process. Keep that out
        // of the fixture so a refusal tests the intended parent predicate.
        diagnostics::clear_inherited_loader_variables(&mut command);
        if stop_on_exec {
            // SAFETY: the closure only uses ptrace and reads errno. It runs
            // in the forked fixture before exec, not in the test process.
            unsafe {
                command.pre_exec(refusals::trace_me);
            }
        }
        let mut browser = Browser(Running(command.spawn().unwrap()));
        let exe = PathBuf::from(format!("/proc/{}/exe", browser.0 .0.id()));
        if stop_on_exec {
            refusals::stop_after_browser_exec(browser.0 .0.id());
            assert_eq!(fs::read_link(&exe).unwrap(), image);
        } else {
            wait_for("the requested browser executable", || {
                assert!(
                    browser.0 .0.try_wait().unwrap().is_none(),
                    "{image:?} exited before the probe"
                );
                fs::read_link(&exe)
                    .is_ok_and(|current| current == image)
                    .then_some(())
            });
        }
        Self { browser, scratch }
    }

    fn step1(&self) -> Result<HostParentAttestation, String> {
        fs::write(self.scratch.join("begin"), []).unwrap();
        wait_for("step 1", || {
            if let Ok(error) = fs::read_to_string(self.scratch.join("refused")) {
                return (!error.is_empty()).then_some(Err(error));
            }
            let bytes = fs::read(self.scratch.join("attestation")).ok()?;
            serde_json::from_slice(&bytes).ok().map(Ok)
        })
    }
}

fn browser_under_test() -> (&'static Path, LinuxBrowser, &'static str) {
    match std::env::var("CK_IMAGE_TEST_DISTRO").as_deref() {
        Ok("ubuntu" | "fedora") => (
            Path::new("/opt/google/chrome/chrome"),
            LinuxBrowser::GoogleChrome,
            "google-chrome-stable",
        ),
        Ok("debian") => (
            Path::new("/usr/lib/chromium/chromium"),
            LinuxBrowser::Chromium,
            "chromium",
        ),
        other => panic!("expected a provisioned Ubuntu, Debian or Fedora runner, got {other:?}"),
    }
}

fn browser_args(profile: &Path) -> Vec<String> {
    vec![
        "--headless".into(),
        "--no-sandbox".into(),
        "--disable-dev-shm-usage".into(),
        "--no-first-run".into(),
        "--disable-background-networking".into(),
        format!("--user-data-dir={}", profile.display()),
        "about:blank".into(),
    ]
}

#[test]
#[ignore = "ci: requires a real packaged browser; run by the real-browser CI job"]
fn browser_exec_after_child_start_is_refused() {
    linux::probe_kernel().expect("real-browser CI needs the production kernel floor");
    let (path, _, _) = browser_under_test();
    let profile = Scratch::new();
    let fixture = Fixture::new(path, &browser_args(&profile.0));
    diagnostics::report("exec-after-child fixture parent", fixture.browser.0 .0.id());
    assert_eq!(
        fixture.step1().unwrap_err(),
        "no non-leader parent thread predates the host"
    );
}

#[test]
#[ignore = "ci: records the kernel behavior on a disposable GitHub runner"]
fn running_fixture_executable_write_open_reports_etxtbsy() {
    let image = std::env::current_exe().unwrap();
    let kernel = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap();
    let error = fs::OpenOptions::new().write(true).open(&image).unwrap_err();
    println!(
        "Linux {} write-open of the running fixture: {error}",
        kernel.trim()
    );
    assert_eq!(error.raw_os_error(), Some(libc::ETXTBSY));
}

#[test]
#[ignore = "ci: requires system Python; run by the real-browser CI job"]
fn python_parent_is_refused() {
    let python = fs::canonicalize("/usr/bin/python3").unwrap();
    let fixture = Fixture::new(
        &python,
        &["-c".into(), "import time; time.sleep(30)".into()],
    );
    let error = fixture.step1().unwrap_err();
    assert_eq!(
        error,
        "running browser is outside the allowed package paths"
    );
}
