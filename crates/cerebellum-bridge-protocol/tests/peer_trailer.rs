use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
};

#[test]
fn assert_unsigned_refuses_even_a_malformed_trailer_marker() {
    let path = scratch();
    for (bytes, message) in [
        (b"MZ".as_slice(), None),
        (b"MZCKPEER01", Some("image ends in peer trailer magic")),
        (b"MZCKPEER02", Some("image ends in peer trailer magic")),
    ] {
        fs::write(&path, bytes).unwrap();
        let output = tool(&["assert-unsigned".as_ref(), path.as_ref()]);
        match message {
            None => assert!(output.status.success(), "{output:?}"),
            Some(message) => assert_failure(&output, message),
        }
    }
    fs::remove_file(path).unwrap();
}

/// The release scripts compare this word before they sign or check anything.
#[test]
fn the_tool_names_the_root_it_trusts() {
    let output = tool(&["trust-root".as_ref()]);
    let name: &[u8] = if cfg!(feature = "bridge-test-identities") {
        b"throwaway\n"
    } else {
        b"production\n"
    };
    assert_eq!(output.stdout, name);
}

/// The release workflow names the key by its ID. It has to be the one that the
/// programs carry, or the workflow would stop only after the tag.
#[cfg(not(feature = "bridge-test-identities"))]
#[test]
fn the_release_signs_with_the_built_in_key() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows");
    let key_id = cerebellum_bridge_protocol::BUILT_IN_PEER_KEY.key_id;
    let release = fs::read_to_string(root.join("release.yml")).unwrap();
    assert!(release.contains(&format!("\n  BRIDGE_PEER_KEY_ID: \"{key_id}\"\n")));
    let known = tool(&["check-key", "--key-list", "built-in", key_id].map(AsRef::as_ref));
    assert!(known.status.success(), "{known:?}");
    for other in ["bridge-test-peer-1", "cerebellum-peer-2"] {
        assert_failure(
            &tool(&["check-key", "--key-list", "built-in", other].map(AsRef::as_ref)),
            "the signing key isn't the one inside this build",
        );
    }
}

#[cfg(not(feature = "bridge-test-identities"))]
#[test]
fn without_a_production_root_no_key_list_is_accepted() {
    assert!(cerebellum_bridge_protocol::production_root().is_none());
    let path = scratch();
    fs::write(&path, b"image").unwrap();
    let path_arg = path.as_os_str();
    let target = "x86_64-unknown-linux-gnu".as_ref();
    for args in [
        vec![
            "check-key".as_ref(),
            "--key-list".as_ref(),
            path_arg,
            "k".as_ref(),
        ],
        vec![
            "sign".as_ref(),
            "--key-list".as_ref(),
            path_arg,
            "k".as_ref(),
            path_arg,
            "host".as_ref(),
            target,
            "1".as_ref(),
        ],
        vec![
            "verify".as_ref(),
            "--key-list".as_ref(),
            path_arg,
            path_arg,
            "host".as_ref(),
            target,
        ],
    ] {
        assert_failure(
            &tool(&args),
            "this build has no CortexKit root key to check a key list with; use --key-list built-in",
        );
        assert_eq!(fs::read(&path).unwrap(), b"image");
    }
    fs::remove_file(path).unwrap();
}

/// `scripts/release-build.sh` always sets this variable for the compiler. The
/// guard is compiled alone here, exactly as the crate compiles it when the test
/// root is part of the build.
#[test]
fn a_release_build_with_the_test_root_does_not_compile() {
    const RELEASE: &str = "CEREBELLUM_RELEASE_SIGNING_TOPOLOGY_REVISION";
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = fs::read_to_string(root.join("../../scripts/release-build.sh")).unwrap();
    assert!(script.contains(&format!("\nexport {RELEASE}=\"")));

    let output = scratch();
    let compile = |release: bool| {
        let mut command = Command::new(std::env::var_os("RUSTC").unwrap_or("rustc".into()));
        command
            .args([
                "--edition=2021",
                "--crate-type=lib",
                "--crate-name=release_guard",
            ])
            .args(["--emit=metadata", "-o"])
            .arg(&output)
            .arg(root.join("src/trust_root/release_guard.rs"))
            .env_remove(RELEASE);
        if release {
            command.env(RELEASE, "signing-topology/v2");
        }
        run(command)
    };
    let allowed = compile(false);
    assert!(allowed.status.success(), "{allowed:?}");
    let refused = compile(true);
    assert!(!refused.status.success());
    let message = String::from_utf8_lossy(&refused.stderr);
    assert!(
        message.contains("bridge-test-identities is forbidden in attested release builds"),
        "{message}"
    );
    let _ = fs::remove_file(output);
}

fn tool(args: &[&std::ffi::OsStr]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_peer-trailer"));
    command.args(args);
    run(command)
}

#[allow(
    clippy::disallowed_methods,
    reason = "the signing tool and the compiler open no window"
)]
fn run(mut command: Command) -> Output {
    command.stdin(Stdio::null()).output().unwrap()
}

fn assert_failure(output: &Output, message: &str) {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!("peer-trailer: {message}\n")
    );
}

fn scratch() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "peer-trailer-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

/// The commands that a release rehearsal runs, with the real tool.
#[cfg(feature = "bridge-test-identities")]
#[test]
fn a_rehearsal_signs_and_checks_with_throwaway_keys() {
    use cerebellum_bridge_protocol::test_identities::{key, DATA_DIR_ENV};
    use ed25519_dalek::pkcs8::{EncodePrivateKey, EncodePublicKey};
    use std::ffi::OsStr;

    let folder = scratch();
    fs::create_dir_all(&folder).unwrap();
    let file = |name: &str, bytes: &[u8]| {
        let path = folder.join(name);
        fs::write(&path, bytes).unwrap();
        path
    };
    let private = |id: &str| key(id).to_pkcs8_pem(Default::default()).unwrap();
    let root = file("root.pem", private("root").as_bytes());
    let public = key("root").verifying_key();
    let public = public.to_public_key_pem(Default::default()).unwrap();
    let public = file("root.pub", public.as_bytes());
    let signer = file("key.pem", private("signer").as_bytes());
    let image = file("image", b"image");
    let rehearse = |args: &[&OsStr], stdin: Stdio| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_peer-trailer"));
        command
            .args(args)
            .stdin(stdin)
            .env("CK_BRIDGE_REHEARSAL_ROOT", &public)
            .env(DATA_DIR_ENV, folder.join("data"));
        #[allow(
            clippy::disallowed_methods,
            reason = "the signing tool opens no window"
        )]
        let output = command.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        output.stdout
    };
    let make = ["rehearsal-key-list".as_ref(), "rehearsal-1".as_ref()];
    let make = [&make[..], &[root.as_ref(), signer.as_ref()]].concat();
    let list = file("list.json", &rehearse(&make, Stdio::null()));
    let common = ["--key-list".as_ref(), list.as_os_str()];
    let target = "x86_64-unknown-linux-gnu".as_ref();
    let sign = [
        &["sign".as_ref()],
        &common[..],
        &["rehearsal-1".as_ref(), image.as_ref(), "host".as_ref()],
        &[target, "1".as_ref()],
    ]
    .concat();
    rehearse(&sign, fs::File::open(&signer).unwrap().into());
    let verify = [
        &["verify".as_ref()],
        &common[..],
        &[image.as_ref(), "host".as_ref(), target],
    ]
    .concat();
    rehearse(&verify, Stdio::null());
    fs::remove_dir_all(folder).unwrap();
}
