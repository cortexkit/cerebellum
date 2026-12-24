use std::process::{Command, Output};

fn host_binary() -> std::path::PathBuf {
    cortexkit_test_support::ckdev_binary(env!("CARGO_BIN_EXE_ck-cerebellum-native-host"))
}

fn run(args: &[&str]) -> Output {
    let scratch = cortexkit_test_support::ScratchDir::new("cknh-help");
    #[allow(
        clippy::disallowed_methods,
        reason = "this standalone help probe only runs the native messaging host"
    )]
    let output = Command::new(host_binary())
        .args(args)
        .env("HOME", scratch.path())
        .env("CHROME_CONFIG_HOME", scratch.path())
        .env("XDG_CONFIG_HOME", scratch.path())
        .env("LOCALAPPDATA", scratch.path())
        .output()
        .unwrap();
    output
}

#[test]
fn help_lists_every_option_and_leaves_stderr_empty() {
    let output = run(&["--help"]);
    assert!(output.status.success(), "--help failed: {output:?}");
    assert!(output.stderr.is_empty(), "--help wrote stderr: {output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    for expected in [
        "--register",
        "--unregister Remove this program's entry from Chrome for the current user and exit.",
        "--version",
        "--help, -h",
    ] {
        assert!(
            stdout.contains(expected),
            "--help hid {expected}: {stdout:?}"
        );
    }
}

#[test]
fn unregister_honors_help_and_refuses_extra_arguments_like_register() {
    let help = run(&["--help"]);
    let unregister_help = run(&["--unregister", "--help"]);
    assert!(unregister_help.status.success(), "{unregister_help:?}");
    assert!(unregister_help.stderr.is_empty(), "{unregister_help:?}");
    assert_eq!(unregister_help.stdout, help.stdout);

    for (extra, reason) in [
        ("--bogus", "unknown option"),
        ("bogus", "unexpected argument"),
    ] {
        let output = run(&["--unregister", extra]);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(
            stderr.lines().next(),
            Some(format!("{reason} \"{extra}\"").as_str())
        );
        assert!(stderr.contains("--help"), "{stderr:?}");
    }
}

#[test]
fn short_help_flag_matches_long_help() {
    let long = run(&["--help"]);
    assert!(long.status.success(), "{long:?}");
    let short = run(&["-h"]);
    assert!(short.status.success(), "{short:?}");
    assert!(short.stderr.is_empty(), "{short:?}");
    assert_eq!(
        short.stdout, long.stdout,
        "-h printed different usage than --help"
    );
}

#[test]
fn unknown_option_is_refused_by_name() {
    let output = run(&["--no-such-option"]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("unknown option \"--no-such-option\""),
        "refusal did not name the option: {stderr:?}"
    );
    assert!(
        stderr.contains("--help"),
        "refusal did not point at --help: {stderr:?}"
    );
}

#[test]
fn chrome_style_trailing_flags_still_start_the_relay() {
    // Chrome appends its own flags after the extension origin; those are not
    // command-line options and must keep reaching the relay instead of the
    // usage error. Without a Chrome parent the relay is refused silently.
    let output = run(&[
        "chrome-extension://ffbopfgglnaaeofdlccenjbaclhhfemi/",
        "--parent-window=1234",
    ]);
    assert!(!output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}
