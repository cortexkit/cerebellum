// Separate binary: re-executes signed, stripped copies of itself with exact child-test names.
//! The hardened-runtime cases of the macOS ability helper launcher.
//!
//! These cases sign two copies of the running test executable, so they live in
//! this small binary rather than in the library's unit-test harness, whose
//! full image is slow to copy, sign and look up on a loaded test Mac. The
//! launcher source and the shared launcher fixture are the library's own
//! files, mounted below with `#[path]`, so there is one copy of each.
#![cfg(target_os = "macos")]

use cerebellum::ability_helper::{
    read_frame, write_frame, Channel, ErrorCode, HelperFuture, Launcher, PermissionStatus, Process,
    Reply, Request, TokenStatus, REPLY_MAX, REQUEST_MAX,
};
use macos::AbilityHelperLauncher;
use paths::{executable_directory, helper_identifier};

/// The launcher and the shared fixture name the unit kind by its library path.
mod ability_source {
    pub(crate) use cerebellum::ability_source::UnitKind;
}

#[path = "../src/test_support.rs"]
mod test_support;

#[path = "../src/ability_helper/paths.rs"]
mod paths;

#[path = "../src/ability_helper/macos.rs"]
mod macos;

#[path = "../src/ability_helper/macos_tests/shared_fixture.rs"]
mod shared_fixture;

mod macos_tests {
    // The launcher's test seam names its fixture type at this path.
    pub(crate) use super::shared_fixture::Fixture;

    use super::shared_fixture::{
        assert_fd3_case, copy_bounded, test_name, write_expected_peer, TestImage, BOUND, PEER_OK,
    };
    use cerebellum::login_capture::run_bounded;
    use cerebellum_macos::bundle_code_signing_identity;
    use std::{ffi::OsStr, fs, io::Read, path::Path, time::Duration};

    const PEER_OK_PIM: &str = "peer_ok_pim_child";
    const PEER_WRONG_ID: &str = "wrong_identifier_child";
    const PEER_WRONG_LEAF: &str = "wrong_leaf_child";
    const HARDENED_LAUNCHER: &str = concat!(module_path!(), "::hardened_launcher_fixture");
    const HARDENED_HELPER: &str = "ckdev-ability-fda";
    /// The nested launcher lists here, one per line, the peer children it
    /// started and checked, after the last one.
    const CASES_SERVED: &str = "cases-served";
    /// The cases the nested launcher runs, in order, with whether each peer
    /// child must accept it.
    const HARDENED_CASES: [(&str, bool); 4] = [
        (PEER_OK, true),
        // The same module check passes under the PIM helper's profile.
        (PEER_OK_PIM, true),
        (PEER_WRONG_ID, false),
        (PEER_WRONG_LEAF, false),
    ];

    fn strip_test_image(path: &Path) {
        const STRIP_LIMIT: Duration = Duration::from_secs(60);
        let diagnostics = path.with_extension("strip-stderr");
        let arguments = [
            OsStr::new("-c"),
            OsStr::new("exec /usr/bin/strip -S -x \"$1\" 2>\"$0\""),
            diagnostics.as_os_str(),
            path.as_os_str(),
        ];
        run_bounded(Path::new("/bin/sh"), &arguments, STRIP_LIMIT).unwrap_or_else(|error| {
            panic!(
                "strip for {} failed (deadline {STRIP_LIMIT:?}): {error:?}; stderr: {}",
                path.display(),
                fs::read_to_string(&diagnostics).unwrap_or_default().trim(),
            )
        });
    }

    fn harden_test_image(path: &Path) {
        const SIGNING_LIMIT: Duration = Duration::from_secs(60);
        let identifier = path.file_name().unwrap();
        // run_bounded discards stderr, so the shell sends codesign's diagnostics
        // to a file that a failure message can quote.
        let diagnostics = path.with_extension("codesign-stderr");
        let options = ["-c", "exec /usr/bin/codesign \"$@\" 2>\"$0\""];
        let codesign = [
            "--force",
            "--sign",
            "-",
            "--options",
            "runtime",
            "--identifier",
        ];
        let arguments = options
            .into_iter()
            .map(OsStr::new)
            .chain([diagnostics.as_os_str()])
            .chain(codesign.into_iter().map(OsStr::new))
            .chain([identifier, path.as_os_str()])
            .collect::<Vec<_>>();
        run_bounded(Path::new("/bin/sh"), &arguments, SIGNING_LIMIT).unwrap_or_else(|error| {
            panic!(
                "codesign for {} failed (deadline {SIGNING_LIMIT:?}): {error:?}; stderr: {}",
                path.display(),
                fs::read_to_string(&diagnostics).unwrap_or_default().trim(),
            )
        });
        let _ = fs::remove_file(&diagnostics);
    }

    #[test]
    fn fd3_serves_only_a_verified_hardened_peer_and_closes_at_exit() {
        let image = TestImage::empty();
        let original = std::env::current_exe().unwrap();
        let staging = image.0.join("fixture-image");
        let launcher = image.0.join("ckdev-ability-service");
        let helper = image.0.join(HARDENED_HELPER);
        // Remove debug and local symbols once, from the private staging copy.
        // Both images still need separate signatures, but each signer has less to hash.
        copy_bounded(&original, &staging);
        strip_test_image(&staging);
        copy_bounded(&staging, &launcher);
        fs::rename(staging, &helper).unwrap();
        let original_size = fs::metadata(original).unwrap().len();
        for path in [&launcher, &helper] {
            let size = fs::metadata(path).unwrap().len();
            assert!(
                size < original_size,
                "{} still has the full test image ({size} bytes, original {original_size} bytes)",
                path.display()
            );
        }
        // Sign and launch in the owner-only /tmp directory. Signing beside the test
        // executable or in the per-user $TMPDIR can stall on the macOS runner.
        harden_test_image(&helper);
        harden_test_image(&launcher);
        // Preserve the nested libtest's panic if the launcher exits unsuccessfully.
        let diagnostics = image.0.join("launcher-output");
        let arguments = [
            OsStr::new("-c"),
            OsStr::new("exec \"$@\" >\"$0\" 2>&1"),
            diagnostics.as_os_str(),
            launcher.as_os_str(),
            OsStr::new("--ignored"),
            OsStr::new("--exact"),
            OsStr::new(test_name(HARDENED_LAUNCHER)),
        ];
        run_bounded(Path::new("/bin/sh"), &arguments, BOUND * 6).unwrap_or_else(|error| {
            panic!(
                "hardened launcher fixture: {error:?}; launcher output: {}; peer check: {}",
                fs::read_to_string(&diagnostics).unwrap_or_default(),
                fs::read_to_string(image.0.join("peer-check-error")).unwrap_or_default(),
            )
        });
        // Libtest can exit successfully after running zero tests. Only the nested
        // launcher writes the peer identity in this initially empty directory.
        assert!(
            image.0.join("expected-peer").is_file(),
            "hardened launcher fixture did not run; launcher output: {}",
            fs::read_to_string(&diagnostics).unwrap_or_default(),
        );
        // It lists the cases only after the last one passed, so a launcher that
        // stopped early, or skipped a case, cannot pass here.
        let expected = HARDENED_CASES.map(|(child, _)| child).join("\n");
        assert_eq!(
            fs::read_to_string(image.0.join(CASES_SERVED)).unwrap_or_default(),
            expected,
            "hardened launcher fixture did not finish every case; launcher output: {}",
            fs::read_to_string(&diagnostics).unwrap_or_default(),
        );
    }

    #[tokio::test]
    #[ignore = "started by the signed ability launcher fixture"]
    async fn hardened_launcher_fixture() {
        let executable = std::env::current_exe().unwrap();
        // Find the helper the way the service does, from this process's own
        // executable path, and check that this is the fixture directory.
        let directory =
            super::macos::installed_directory().expect("the launcher's installed directory");
        assert_eq!(
            fs::canonicalize(&directory).unwrap(),
            fs::canonicalize(executable.parent().unwrap()).unwrap()
        );
        write_expected_peer(&directory);
        let path = directory.join(HARDENED_HELPER);
        let requirement = bundle_code_signing_identity(&path, BOUND)
            .unwrap()
            .designated_requirement
            .unwrap();
        let mut served = Vec::new();
        for (child, accepted) in HARDENED_CASES {
            own_helper_image(&executable, &path).unwrap();
            assert_fd3_case(&path, child, requirement.clone(), accepted).await;
            served.push(child);
        }
        fs::write(directory.join(CASES_SERVED), served.join("\n")).unwrap();
    }

    /// Refuses any helper image other than a copy of this same test build,
    /// beside `own` under the fixture helper's name. The signed launcher
    /// fixture checks this before every start, so the real launcher it drives
    /// runs only this binary's own peer children, never another program.
    fn own_helper_image(own: &Path, path: &Path) -> Result<(), String> {
        if path.file_name() != Some(OsStr::new(HARDENED_HELPER)) {
            return Err(format!("{} is not named {HARDENED_HELPER}", path.display()));
        }
        let metadata = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
        if !metadata.file_type().is_file() {
            return Err(format!("{} is not a regular file", path.display()));
        }
        let directory = |path: &Path| {
            path.parent()
                .and_then(|parent| fs::canonicalize(parent).ok())
                .ok_or_else(|| format!("{} has no readable directory", path.display()))
        };
        if directory(path)? != directory(own)? {
            return Err(format!(
                "{} is outside this test's directory",
                path.display()
            ));
        }
        if image_uuid(path)? != image_uuid(own)? {
            return Err(format!("{} is another build", path.display()));
        }
        Ok(())
    }

    /// The UUID the linker gives one build, from its Mach-O load commands.
    /// Stripping symbols and re-signing keep it, so every copy of this test
    /// binary carries the same one and any other program a different one.
    fn image_uuid(path: &Path) -> Result<[u8; 16], String> {
        const MH_MAGIC_64: u32 = 0xfeed_facf;
        const LC_UUID: u32 = 0x1b;
        let refuse = |reason: &str| format!("{}: {reason}", path.display());
        let mut file = fs::File::open(path).map_err(|error| refuse(&error.to_string()))?;
        let mut header = [0u8; 32];
        file.read_exact(&mut header)
            .map_err(|error| refuse(&error.to_string()))?;
        let word = |bytes: &[u8], at: usize| {
            bytes
                .get(at..at + 4)
                .map(|word| u32::from_le_bytes(word.try_into().unwrap()))
        };
        if word(&header, 0) != Some(MH_MAGIC_64) {
            return Err(refuse("not a thin 64-bit Mach-O image"));
        }
        let commands = word(&header, 16).unwrap();
        let mut table = vec![0u8; word(&header, 20).unwrap() as usize];
        file.read_exact(&mut table)
            .map_err(|error| refuse(&error.to_string()))?;
        let mut at = 0;
        for _ in 0..commands {
            let (Some(command), Some(size)) = (word(&table, at), word(&table, at + 4)) else {
                break;
            };
            if command == LC_UUID {
                return table
                    .get(at + 8..at + 24)
                    .map(|uuid| uuid.try_into().unwrap())
                    .ok_or_else(|| refuse("truncated LC_UUID"));
            }
            if size == 0 {
                break;
            }
            at += size as usize;
        }
        Err(refuse("no LC_UUID load command"))
    }

    #[test]
    fn own_helper_image_refuses_anything_but_a_copy_of_this_build() {
        // A copy of this test build stands in for the signed launcher.
        let image = TestImage::new();
        let own = image.path();
        let helper = image.0.join(HARDENED_HELPER);
        fs::hard_link(&own, &helper).unwrap();
        own_helper_image(&own, &helper).unwrap();

        let refused = |path: &Path, reason: &str| {
            let error = own_helper_image(&own, path).expect_err(reason);
            assert!(error.contains(reason), "{error}");
        };
        refused(&own, "is not named");
        let elsewhere = TestImage::empty();
        fs::hard_link(&own, elsewhere.0.join(HARDENED_HELPER)).unwrap();
        refused(
            &elsewhere.0.join(HARDENED_HELPER),
            "outside this test's directory",
        );

        fs::remove_file(&helper).unwrap();
        std::os::unix::fs::symlink(&own, &helper).unwrap();
        refused(&helper, "not a regular file");

        // A well-formed image of another build: a 64-bit Mach-O header and a
        // single LC_UUID command holding a UUID no linker output has.
        fs::remove_file(&helper).unwrap();
        let mut foreign = Vec::new();
        for word in [0xfeed_facf_u32, 0x0100_000c, 0, 2, 1, 24, 0, 0, 0x1b, 24] {
            foreign.extend(word.to_le_bytes());
        }
        foreign.extend([0; 16]);
        fs::write(&helper, foreign).unwrap();
        refused(&helper, "is another build");

        // A system program is a universal image, never a copy of this build.
        fs::remove_file(&helper).unwrap();
        copy_bounded(Path::new("/bin/sleep"), &helper);
        refused(&helper, "not a thin 64-bit Mach-O image");
    }
}
