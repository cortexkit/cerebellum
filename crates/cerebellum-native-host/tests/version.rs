use std::process::Command;

#[test]
fn closed_reader_is_not_a_failure_for_the_hosts_help_or_version() {
    let host =
        cortexkit_test_support::ckdev_binary(env!("CARGO_BIN_EXE_ck-cerebellum-native-host"));
    for flag in ["--version", "--help", "-h"] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        #[allow(
            clippy::disallowed_methods,
            reason = "the native host exits before opening a Chrome connection for these flags"
        )]
        let output = Command::new(&host)
            .arg(flag)
            .stdout(writer)
            .output()
            .unwrap();
        assert!(output.status.success(), "{flag}: {output:?}");
        assert!(output.stderr.is_empty(), "{flag}: {output:?}");
    }
}

#[test]
fn version_prints_package_version_and_clean_build_revision_without_a_browser() {
    #[allow(
        clippy::disallowed_methods,
        reason = "this standalone version probe only runs the native messaging host"
    )]
    let output = Command::new(cortexkit_test_support::ckdev_binary(env!(
        "CARGO_BIN_EXE_ck-cerebellum-native-host"
    )))
    .arg("--version")
    .output()
    .expect("start the native host");

    assert!(output.status.success(), "native host --version failed");
    let mut expected = concat!("ck-cerebellum-native-host ", env!("CARGO_PKG_VERSION")).to_owned();
    let revision = env!("CEREBELLUM_BUILD_REV");
    if env!("CEREBELLUM_BUILD_TREE") == "clean" && revision != "unknown" {
        assert_eq!(revision.len(), 40);
        assert!(revision.bytes().all(|byte| byte.is_ascii_hexdigit()));
        expected.push_str(&format!(" ({revision})"));
    }
    expected.push('\n');
    assert_eq!(output.stdout, expected.as_bytes());
    assert!(output.stderr.is_empty());
}

#[test]
fn a_chrome_invocation_does_not_print_version_text() {
    #[allow(
        clippy::disallowed_methods,
        reason = "this standalone version probe only runs the native messaging host"
    )]
    let output = Command::new(cortexkit_test_support::ckdev_binary(env!(
        "CARGO_BIN_EXE_ck-cerebellum-native-host"
    )))
    .args([
        "chrome-extension://ffbopfgglnaaeofdlccenjbaclhhfemi/",
        "--version",
    ])
    .output()
    .expect("start the native host without a Chrome parent");

    assert!(!output.status.success(), "a non-Chrome parent was admitted");
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
}
