use super::*;
use std::io;
use std::process::Stdio;

fn loader_variable_names(environment: &[u8]) -> Vec<String> {
    let mut names: Vec<_> = environment
        .split(|&byte| byte == 0)
        .filter_map(|entry| {
            let end = entry.iter().position(|&byte| byte == b'=')?;
            let name = &entry[..end];
            name.starts_with(b"LD_")
                .then(|| name.escape_ascii().to_string())
        })
        .collect();
    names.sort_unstable();
    names.dedup();
    names
}

fn nonleader_threads(pid: u32) -> io::Result<usize> {
    let leader = pid.to_string();
    fs::read_dir(format!("/proc/{pid}/task"))?.try_fold(0, |count, entry| {
        Ok(count + usize::from(entry?.file_name() != leader.as_str()))
    })
}

fn tracer_pid(pid: u32) -> io::Result<u32> {
    let status = fs::read(format!("/proc/{pid}/status"))?;
    status
        .split(|&byte| byte == b'\n')
        .find_map(|line| line.strip_prefix(b"TracerPid:"))
        .and_then(|value| str::from_utf8(value.trim_ascii()).ok())
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| io::Error::other("proc status has no valid TracerPid"))
}

pub(crate) fn report(label: &str, pid: u32) {
    let tracer = tracer_pid(pid);
    let loader = fs::read(format!("/proc/{pid}/environ"))
        .map(|environment| loader_variable_names(&environment));
    let threads = nonleader_threads(pid);
    println!("{label}: pid={pid} TracerPid={tracer:?} LD_* names={loader:?} non-leader threads={threads:?}");
}

pub(crate) fn clear_inherited_loader_variables(command: &mut Command) {
    for (name, _) in std::env::vars_os() {
        if name.as_encoded_bytes().starts_with(b"LD_") {
            command.env_remove(name);
        }
    }
}

fn installed_launcher_readings(launcher: &Path, image: &Path) {
    let scratch = Scratch::new();
    let mut command = Command::new(launcher);
    command
        .args(browser_args(&scratch.join("profile")))
        .env("HOME", &scratch.0)
        .env("XDG_CONFIG_HOME", scratch.join("config"))
        .env("XDG_CACHE_HOME", scratch.join("cache"))
        .env("XDG_DATA_HOME", scratch.join("data"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .current_dir(&scratch.0)
        .process_group(0);
    // Measure what the installed launcher adds, not Cargo's test-runner environment.
    clear_inherited_loader_variables(&mut command);
    let mut browser = Browser(Running(command.spawn().unwrap()));
    let pid = browser.0 .0.id();
    let proc_exe = PathBuf::from(format!("/proc/{pid}/exe"));
    let check_live = |browser: &mut Browser| {
        assert!(
            browser.0 .0.try_wait().unwrap().is_none(),
            "{launcher:?} exited before its browser could be measured"
        );
    };
    wait_for("the installed launcher's browser image", || {
        check_live(&mut browser);
        fs::read_link(&proc_exe)
            .is_ok_and(|observed| observed == image)
            .then_some(())
    });
    // Wait briefly for browser initialization, but still report zero threads
    // if the packaged program never starts another one.
    let _ = poll_until(Instant::now() + Duration::from_secs(2), || {
        check_live(&mut browser);
        nonleader_threads(pid).ok().filter(|&threads| threads > 0)
    });
    report(&format!("installed launcher {}", launcher.display()), pid);
}

#[test]
#[ignore = "ci: launches installed browsers with disposable profiles on hosted CI"]
fn installed_browser_launchers_report_loader_names_tracer_and_threads() {
    report(
        "Cargo test process (not the browser baseline)",
        std::process::id(),
    );
    let (image, kind, _) = browser_under_test();
    let launcher = match kind {
        LinuxBrowser::GoogleChrome => "/usr/bin/google-chrome-stable",
        LinuxBrowser::Chromium => "/usr/bin/chromium",
    };
    installed_launcher_readings(Path::new(launcher), image);

    let snap_launcher = Path::new("/snap/bin/chromium");
    if snap_launcher.exists() {
        let snap_image = fs::canonicalize("/snap/chromium/current/usr/lib/chromium-browser/chrome")
            .expect("installed Chromium snap executable");
        installed_launcher_readings(snap_launcher, &snap_image);
    } else {
        println!("{snap_launcher:?} is not installed; no snap reading");
    }
}

#[test]
fn loader_diagnostic_prints_sorted_names_without_values() {
    assert_eq!(
        loader_variable_names(
            b"USER_START=LD_PRELOAD\0LD_PRELOAD=private\0LD_AUDIT=\0LD_PRELOAD=other\0"
        ),
        ["LD_AUDIT", "LD_PRELOAD"],
    );
}
