#[cfg(unix)]
use super::*;
#[cfg(unix)]
use std::process::Command;

/// The probe tests below run this test binary again as a child with a
/// launch nonce, the way the daemon starts the module. This is the child
/// side; run normally it finds no probe mode and does nothing.
const PROBE_MODE: &str = "CEREBELLUM_LAUNCH_NONCE_PROBE";
#[cfg(unix)]
const PROBE_TEST: &str = "launch_nonce::tests::launch_nonce_probe_child";
#[cfg(unix)]
const PROBE_NONCE: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// What the grandchild reports: whether descriptor 3 is open in it, then
/// its whole environment. `/usr/bin/env` rather than a copied fixture:
/// a binary under `$TMPDIR` can hang on macOS system policy checks.
#[cfg(unix)]
fn run_grandchild() -> String {
    let output = without_launch_nonce(&mut Command::new("/bin/sh"))
        .args([
            "-c",
            "for fd in 3 4; do if [ -e /dev/fd/$fd ]; then echo fd$fd=open; else echo fd$fd=closed; fi; done; exec /usr/bin/env",
        ])
        .current_dir("/tmp")
        .output()
        .expect("run the grandchild");
    assert!(output.status.success(), "grandchild failed: {output:?}");
    String::from_utf8(output.stdout).expect("grandchild output is UTF-8")
}

#[tokio::test]
async fn launch_nonce_probe_child() {
    let Some(mode) = std::env::var_os(PROBE_MODE) else {
        return;
    };
    #[cfg(unix)]
    {
        let spawn_first = mode == "spawn-first" || mode == "channel-spawn-first";
        let early = spawn_first.then(run_grandchild);
        read_before_any_spawn();
        let channel =
            subc_os::registration_channel::take_registration_channel().expect("take handoff");
        let late = run_grandchild();
        let grandchild = early.unwrap_or(late);
        if mode == "channel" || mode == "channel-spawn-first" {
            assert!(channel.is_some());
            assert!(for_hello().unwrap().is_none());
            assert!(for_consumer_identity().is_none());
            let (tx, mut rx) = tokio::sync::mpsc::channel(1);
            crate::send_hello_for_test(
                &tx,
                &crate::ModuleConfigForTest {
                    module_id: "cerebellum".into(),
                },
            )
            .await
            .unwrap();
            let hello: serde_json::Value =
                serde_json::from_slice(&rx.recv().await.unwrap().body).unwrap();
            assert!(hello.get("launch_nonce").is_none());
            assert_eq!(hello["manifest"]["registration_channel"], true);
        } else {
            assert_eq!(for_consumer_identity().as_deref(), Some(PROBE_NONCE));
        }
        let provenance = crate::manifest::build("cerebellum")
            .provenance
            .and_then(|provenance| provenance.launch_nonce_source)
            .map_or_else(
                || "none".to_string(),
                |source| source.wire_name().to_string(),
            );
        println!("probe:source={provenance}");
        println!(
            "probe:hello_nonce_matches={}",
            for_hello().ok().flatten().as_deref() == Some(PROBE_NONCE)
        );
        for line in grandchild.lines() {
            println!("probe:grandchild:{line}");
        }
    }
    #[cfg(not(unix))]
    let _ = mode;
}

/// Start this test binary as the daemon would start the module: with the
/// environment copy of the nonce, and, when `pipe` is set, with the pipe on
/// descriptor 3. Returns the probe's report lines.
#[cfg(unix)]
fn probe(mode: &str, pipe: bool) -> Vec<String> {
    let mut command = Command::new(std::env::current_exe().expect("test binary"));
    command
        .args([PROBE_TEST, "--exact", "--nocapture", "--test-threads=1"])
        .env(PROBE_MODE, mode)
        .env(subc_os::LAUNCH_NONCE_ENV, PROBE_NONCE)
        .env_remove(subc_os::LAUNCH_NONCE_FD_ENV)
        // The Windows delivery variables, which a Unix accessor never
        // reads. They are set so the removal check covers them too.
        .env(
            subc_os::LAUNCH_NONCE_PIPE_ENV,
            r"\\.\pipe\cerebellum-probe-unused",
        )
        .env(subc_os::LAUNCH_NONCE_PIPE_FALLBACK_ENV, "env");
    for name in [
        subc_os::registration_channel::REGISTRATION_FD_ENV,
        subc_os::registration_channel::REGISTRATION_PIPE_ENV,
        subc_os::registration_channel::DAEMON_PID_ENV,
    ] {
        command.env_remove(name);
    }
    let _registration_parent = if mode.starts_with("channel") {
        let (parent, child, metadata) =
            subc_os::registration_channel::registration_socketpair().unwrap();
        command
            .env(subc_os::registration_channel::REGISTRATION_FD_ENV, metadata)
            .env(
                subc_os::registration_channel::REGISTRATION_PIPE_ENV,
                "unused-test-pipe",
            )
            .env(
                subc_os::registration_channel::DAEMON_PID_ENV,
                std::process::id().to_string(),
            );
        let mut slots = subc_os::registration_channel::ChildDescriptorSlots::default();
        slots.channel(child).unwrap();
        slots.install(&mut command);
        Some(parent)
    } else {
        None
    };
    if pipe {
        let handoff = subc_os::LaunchNonceHandoff::new(PROBE_NONCE).expect("nonce pipe");
        command.env(subc_os::LAUNCH_NONCE_FD_ENV, handoff.fd_env_value());
        handoff.install_last(&mut command);
    }
    let output = command.output().expect("run the probe");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "probe failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
        .lines()
        // Searched for rather than stripped from the start: the test
        // harness prints `test <name> ... ` without a newline before the
        // probe's first line, so that line does not begin with the prefix.
        .filter_map(|line| line.find("probe:").map(|at| line[at + 6..].to_string()))
        .collect()
}

#[cfg(unix)]
fn has(report: &[String], line: &str) -> bool {
    report.iter().any(|reported| reported == line)
}

/// The HELLO nonce and the provenance source come from the same read of the
/// pipe, and the manifest the module sends says `fd`.
#[cfg(unix)]
#[test]
fn provenance_reports_fd_when_the_nonce_came_through_the_pipe() {
    let report = probe("read-first", true);
    assert!(has(&report, "source=fd"), "{report:#?}");
    assert!(has(&report, "hello_nonce_matches=true"), "{report:#?}");
}

#[cfg(unix)]
#[test]
fn provenance_reports_env_when_only_the_environment_copy_was_given() {
    let report = probe("read-first", false);
    assert!(has(&report, "source=env"), "{report:#?}");
    assert!(has(&report, "hello_nonce_matches=true"), "{report:#?}");
}

/// A process the module spawns sees none of the launch-nonce variables,
/// although the module itself was started with all four. The probe mode
/// variable reaching the grandchild shows the environment was inherited at
/// all, so the absence of the others is the removal and not an empty
/// environment.
#[cfg(unix)]
#[test]
fn a_spawned_child_sees_no_launch_nonce_variable() {
    let report = probe("read-first", true);
    assert!(
        has(&report, &format!("grandchild:{PROBE_MODE}=read-first")),
        "the grandchild did not inherit the environment at all: {report:#?}"
    );
    for name in [
        subc_os::LAUNCH_NONCE_ENV,
        subc_os::LAUNCH_NONCE_FD_ENV,
        subc_os::LAUNCH_NONCE_PIPE_ENV,
        subc_os::LAUNCH_NONCE_PIPE_FALLBACK_ENV,
    ] {
        assert!(
            !report
                .iter()
                .any(|line| line.starts_with(&format!("grandchild:{name}="))),
            "{name} reached the grandchild: {report:#?}"
        );
    }
}

/// Once the nonce is read, a spawned child has nothing at descriptor 3.
/// The spawn-first run is the control: a child started before the read
/// does see the pipe there, so the check can see an inherited pipe and the
/// read-first answer is the read closing it, not a blind check.
#[cfg(unix)]
#[test]
fn a_child_spawned_after_the_read_does_not_inherit_the_pipe() {
    let control = probe("spawn-first", true);
    assert!(
        has(&control, "grandchild:fd3=open"),
        "a child spawned before the read should have inherited the pipe: {control:#?}"
    );
    let report = probe("read-first", true);
    assert!(has(&report, "grandchild:fd3=closed"), "{report:#?}");
}

#[cfg(unix)]
#[test]
fn channel_hello_omits_nonce_and_children_inherit_neither_channel_nor_metadata() {
    let control = probe("channel-spawn-first", false);
    assert!(has(&control, "grandchild:fd4=open"), "{control:#?}");
    let report = probe("channel", false);
    assert!(has(&report, "source=none"), "{report:#?}");
    assert!(has(&report, "grandchild:fd4=closed"), "{report:#?}");
    for name in [
        subc_os::registration_channel::REGISTRATION_FD_ENV,
        subc_os::registration_channel::REGISTRATION_PIPE_ENV,
        subc_os::registration_channel::DAEMON_PID_ENV,
        subc_os::LAUNCH_NONCE_ENV,
        subc_os::LAUNCH_NONCE_FD_ENV,
        subc_os::LAUNCH_NONCE_PIPE_ENV,
        subc_os::LAUNCH_NONCE_PIPE_FALLBACK_ENV,
    ] {
        assert!(
            !report
                .iter()
                .any(|line| line.starts_with(&format!("grandchild:{name}="))),
            "{name} inherited"
        );
    }
}
