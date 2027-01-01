// Separate binary: re-executes signed, stripped copies of itself with exact child-test names.
//! The macOS ability helper launcher cases that start helper copies of the
//! running test executable directly, without the library's session manager.
//!
//! Each case copies this executable, and the hardened-runtime case signs two
//! stripped copies, so they live in this small binary rather than in the
//! library's unit-test harness, whose full image is slow to copy, sign and
//! look up on a loaded test Mac. The launcher source and the shared launcher
//! fixture are the library's own files, mounted below with `#[path]`, so there
//! is one copy of each.
#![cfg(target_os = "macos")]

use cerebellum::ability_helper::{
    Channel, ErrorCode, HelperFuture, Launcher, PermissionStatus, Process, Request, TokenStatus,
};
use paths::{helper_directory, helper_identifier, helper_requirement};

/// The launcher and the shared fixture name the unit kind by its library path.
mod ability_source {
    pub(crate) use cerebellum::ability_source::UnitKind;
}

// The Mail fixtures in the library's test support depend on its private modules.
// The standalone launcher needs only the shared timeout.
#[path = "../../cerebellum-permissions/src/test_support/hang_guard.rs"]
mod test_support;

#[path = "../../cerebellum-ability-service/src/ability_helper/paths.rs"]
mod paths;

#[path = "../../cerebellum-ability-service/src/ability_helper/macos.rs"]
mod macos;

#[path = "../../cerebellum-ability-service/src/ability_helper/macos_tests/shared_fixture.rs"]
mod shared_fixture;

mod macos_tests {
    // The launcher's test seam names its fixture type at this path.
    pub(crate) use super::shared_fixture::Fixture;

    use super::{
        helper_identifier,
        macos::AbilityHelperLauncher,
        shared_fixture::{
            copy_bounded, designated_requirement, fixture, observe_spawn, status, test_name,
            write_expected_peer, TestImage, BOUND, CHILD_COMMIT, PEER_OK,
        },
    };
    use crate::ability_source::UnitKind;
    use cerebellum::{
        ability_helper::{
            read_frame, write_frame, ErrorCode, HelperFuture, Launcher, PermissionStatus, Process,
            Reply, REPLY_MAX, REQUEST_MAX,
        },
        login_capture::run_bounded,
    };
    use cerebellum_ability::Token;
    use cerebellum_macos::{bundle_code_signing_identity, process_start_time, ProcessStartTime};
    use std::{
        ffi::OsStr,
        fs,
        io::{self, Read},
        os::unix::fs::{FileExt, PermissionsExt},
        path::Path,
        sync::{mpsc, Arc, Mutex},
        task::{Context, Waker},
        time::Duration,
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        sync::Notify,
        time::timeout,
    };

    const PEER_OK_PIM: &str = "peer_ok_pim_child";
    const PEER_AD_HOC: &str = "ad_hoc_child";
    const PEER_UNHARDENED: &str = "unhardened_peer_child";
    const PEER_WRONG_ID: &str = "wrong_identifier_child";
    const PEER_WRONG_LEAF: &str = "wrong_leaf_child";
    const HARDENED_LAUNCHER: &str = concat!(module_path!(), "::hardened_launcher_fixture");
    /// The signed launcher copy's file name; the hardened case runs it.
    const HARDENED_LAUNCHER_IMAGE: &str = "ckdev-ability-service";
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

    /// The one place this binary starts a helper. It first checks that `path`
    /// names an image of this test build, before any caller's start deadline
    /// begins, then returns the launcher's start future unchanged, so callers
    /// keep their timeouts and can drop it to cancel the launch.
    fn start_own_image<'a>(
        launcher: &'a AbilityHelperLauncher,
        path: &'a Path,
    ) -> HelperFuture<'a, io::Result<Box<dyn Process>>> {
        own_image(&std::env::current_exe().unwrap(), path)
            .unwrap_or_else(|error| panic!("refusing to start {}: {error}", path.display()));
        launcher.start(UnitKind::Fda, path)
    }

    /// Accepts only the two images this binary launches, each in a private
    /// test directory: an unmodified copy of the running executable `own`
    /// under the helper's installed name, or, when `own` is the signed
    /// launcher copy, the signed helper copy beside it, which is the same
    /// build stripped and signed separately.
    fn own_image(own: &Path, path: &Path) -> Result<(), String> {
        let refuse = |reason: &str| Err(format!("{}: {reason}", path.display()));
        let metadata = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
        if !metadata.file_type().is_file() {
            return refuse("not a regular file");
        }
        let Some(directory) = path.parent() else {
            return refuse("has no directory");
        };
        private_directory(directory)?;
        let name = path.file_name();
        if name == Some(OsStr::new(helper_identifier(UnitKind::Fda))) {
            if !same_bytes(own, path)? {
                return refuse("not an unmodified copy of this test executable");
            }
        } else if name == Some(OsStr::new(HARDENED_HELPER)) {
            if own.file_name() != Some(OsStr::new(HARDENED_LAUNCHER_IMAGE)) {
                return refuse("only the signed launcher copy starts the signed helper");
            }
            let canonical = |path: &Path| {
                path.parent()
                    .and_then(|parent| fs::canonicalize(parent).ok())
            };
            if canonical(path).is_none() || canonical(path) != canonical(own) {
                return refuse("outside the signed launcher's directory");
            }
            if image_uuid(path)? != image_uuid(own)? {
                return refuse("another build");
            }
        } else {
            return refuse("not a helper name this test launches");
        }
        Ok(())
    }

    /// An owner-only directory directly in /tmp, named as TestImage names it.
    fn private_directory(directory: &Path) -> Result<(), String> {
        let refuse = |reason: &str| Err(format!("{}: {reason}", directory.display()));
        let metadata = fs::symlink_metadata(directory).map_err(|error| error.to_string())?;
        if !metadata.is_dir() || metadata.permissions().mode() & 0o777 != 0o700 {
            return refuse("not an owner-only directory");
        }
        let named = directory
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|name| name.starts_with("ck-ability-launch-"));
        let in_tmp = directory
            .parent()
            .and_then(|parent| fs::canonicalize(parent).ok())
            == fs::canonicalize("/tmp").ok();
        if !named || !in_tmp {
            return refuse("not a private test image directory in /tmp");
        }
        Ok(())
    }

    /// Whether two files hold the same bytes, read in fixed-size chunks.
    fn same_bytes(left: &Path, right: &Path) -> Result<bool, String> {
        let open = |path: &Path| {
            fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))
        };
        let (mut left, mut right) = (open(left)?, open(right)?);
        let length = |file: &fs::File| file.metadata().map(|metadata| metadata.len());
        if length(&left).map_err(|error| error.to_string())?
            != length(&right).map_err(|error| error.to_string())?
        {
            return Ok(false);
        }
        let (mut ours, mut theirs) = (vec![0u8; 1 << 16], vec![0u8; 1 << 16]);
        loop {
            let read = left.read(&mut ours).map_err(|error| error.to_string())?;
            if read == 0 {
                return Ok(true);
            }
            right
                .read_exact(&mut theirs[..read])
                .map_err(|error| error.to_string())?;
            if ours[..read] != theirs[..read] {
                return Ok(false);
            }
        }
    }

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
        // Verify the new signature before timing the launcher's independent
        // check. A cold validation on macOS can take longer than the launch.
        let staged = bundle_code_signing_identity(&helper, crate::test_support::HANG_GUARD)
            .expect("verify the newly signed helper before running the launcher");
        assert!(staged.signed && staged.ad_hoc);
        let staged_requirement = staged
            .designated_requirement
            .expect("signed helper requirement");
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
        assert_eq!(
            fs::read_to_string(image.0.join("checked-helper")).unwrap(),
            staged_requirement,
            "the launcher must verify the same helper that staging signed"
        );
    }

    #[tokio::test]
    #[ignore = "helper: started by the signed ability launcher fixture"]
    async fn hardened_launcher_fixture() {
        let executable = std::env::current_exe().unwrap();
        // Find the helper the way the service does, from this process's own
        // executable path, and check that this is the fixture directory.
        let directory = super::macos::installed_directory(UnitKind::Fda)
            .expect("the launcher's installed directory");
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
            assert_fd3_case(&path, child, requirement.clone(), accepted).await;
            served.push(child);
        }
        fs::write(directory.join("checked-helper"), requirement).unwrap();
        fs::write(directory.join(CASES_SERVED), served.join("\n")).unwrap();
    }

    async fn hello(process: &mut dyn Process) {
        // macOS may take time to start a copy of the test binary after release.
        // This guard bounds fixture startup, not the helper's protocol deadlines.
        let reply: Reply = timeout(
            crate::test_support::HANG_GUARD,
            read_frame(process.channel(), REPLY_MAX),
        )
        .await
        .expect("helper fixture did not send Hello after release")
        .unwrap();
        assert!(matches!(reply, Reply::Hello { build_commit } if build_commit == CHILD_COMMIT));
    }

    /// Starts `child` from the image at `path` through the real launcher, sends
    /// one status request, and checks that the reply is the granted status only
    /// when `accepted`. It then checks that the launcher released the same process
    /// it spawned from `path`, that the helper closes with no further bytes, and
    /// that reaping ends that exact process.
    async fn assert_fd3_case(path: &Path, child: &str, child_requirement: String, accepted: bool) {
        let mut fixture = fixture(child);
        fixture.requirement = Some(Ok(child_requirement));
        let spawned = Arc::new(Mutex::new(None));
        fixture.on_spawn = Some(Arc::new({
            let spawned = spawned.clone();
            move |path, child| {
                *spawned.lock().unwrap() = Some((path.to_owned(), child.generation()))
            }
        }));
        let released = Arc::new(Mutex::new(None));
        fixture.on_release = Some(Arc::new({
            let released = released.clone();
            move |generation| *released.lock().unwrap() = Some(generation)
        }));
        let launcher = AbilityHelperLauncher { fixture };
        let mut process = timeout(BOUND, start_own_image(&launcher, path))
            .await
            .unwrap()
            .unwrap();
        let (spawned_path, generation) = spawned
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(|| panic!("{child}: the launcher spawned no suspended child"));
        assert_eq!(spawned_path, path, "{child}: spawned another image");
        assert_eq!(
            released.lock().unwrap().take(),
            Some(generation),
            "{child}: released a process other than the one it spawned"
        );
        hello(process.as_mut()).await;
        write_frame(process.channel(), &status(), REQUEST_MAX)
            .await
            .unwrap();
        let reply: Reply = timeout(BOUND, read_frame(process.channel(), REPLY_MAX))
            .await
            .unwrap()
            .unwrap();
        if accepted {
            assert!(
                matches!(&reply, Reply::Status { tokens } if tokens.len() == 1 && tokens[0].token == Token::Mail && tokens[0].status == PermissionStatus::Granted),
                "{reply:?}; {}",
                fs::read_to_string(path.with_file_name("peer-check-error")).unwrap_or_default(),
            );
        } else {
            assert!(
                matches!(
                    reply,
                    Reply::Error {
                        code: ErrorCode::HelperUnverified
                    }
                ),
                "{child}: {reply:?}"
            );
        }
        process.channel().shutdown().await.unwrap();
        assert_eq!(
            timeout(BOUND, process.channel().read(&mut [0]))
                .await
                .unwrap()
                .unwrap(),
            0,
            "{child}: expected EOF without another frame or dispatch marker"
        );
        timeout(BOUND, process.reap()).await.unwrap().unwrap();
        assert_ne!(
            process_start_time(generation.pid),
            ProcessStartTime::Started(generation.start_time_micros),
            "{child}: the released helper is still running after reap"
        );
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
    fn own_image_accepts_only_copies_of_this_build() {
        let current = std::env::current_exe().unwrap();
        let image = TestImage::new();
        own_image(&current, &image.path()).unwrap();
        // The signed pair: a launcher copy with the helper copy beside it.
        let launcher = image.0.join(HARDENED_LAUNCHER_IMAGE);
        let helper = image.0.join(HARDENED_HELPER);
        fs::hard_link(image.path(), &launcher).unwrap();
        fs::hard_link(image.path(), &helper).unwrap();
        own_image(&launcher, &helper).unwrap();

        let refused = |own: &Path, path: &Path, reason: &str| {
            let error = own_image(own, path).expect_err(reason);
            assert!(error.contains(reason), "{error}");
        };
        refused(
            &current,
            &image.0.join("expected-peer"),
            "not a helper name",
        );
        refused(&current, &helper, "only the signed launcher copy");

        // A private copy that differs from this executable in one byte.
        let modified = TestImage::empty();
        copy_bounded(&current, &modified.path());
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(modified.path())
            .unwrap();
        let middle = file.metadata().unwrap().len() / 2;
        let mut byte = [0];
        file.read_exact_at(&mut byte, middle).unwrap();
        file.write_all_at(&[!byte[0]], middle).unwrap();
        refused(&current, &modified.path(), "not an unmodified copy");

        // A system program under the helper's installed name.
        let system = TestImage::empty();
        copy_bounded(Path::new("/bin/sleep"), &system.path());
        refused(&current, &system.path(), "not an unmodified copy");

        // An unmodified copy in a directory other users can read.
        let shared = TestImage::empty();
        fs::hard_link(image.path(), shared.path()).unwrap();
        fs::set_permissions(&shared.0, fs::Permissions::from_mode(0o755)).unwrap();
        refused(&current, &shared.path(), "not an owner-only directory");

        // A link to an unmodified copy.
        let link = TestImage::empty();
        std::os::unix::fs::symlink(image.path(), link.path()).unwrap();
        refused(&current, &link.path(), "not a regular file");

        // The helper copy away from the signed launcher's directory.
        let elsewhere = TestImage::empty();
        fs::hard_link(image.path(), elsewhere.0.join(HARDENED_HELPER)).unwrap();
        refused(
            &launcher,
            &elsewhere.0.join(HARDENED_HELPER),
            "outside the signed launcher's directory",
        );

        // Another build beside the signed launcher: a 64-bit Mach-O header and
        // a single LC_UUID command holding a UUID no linker output has.
        fs::remove_file(&helper).unwrap();
        let mut foreign = Vec::new();
        for word in [0xfeed_facf_u32, 0x0100_000c, 0, 2, 1, 24, 0, 0, 0x1b, 24] {
            foreign.extend(word.to_le_bytes());
        }
        foreign.extend([0; 16]);
        fs::write(&helper, foreign).unwrap();
        refused(&launcher, &helper, "another build");
    }

    #[tokio::test]
    async fn linker_signed_fd3_peers_refuse_and_close_at_exit() {
        let image = TestImage::new();
        let requirement = designated_requirement(std::process::id());
        assert_fd3_case(&image.path(), PEER_AD_HOC, requirement.clone(), false).await;
        // This test process is the peer: Cargo leaves it linker-signed, without
        // the hardened runtime. The child holds the correct requirement, so only
        // the hardened-runtime check refuses it; the child asserts that reason.
        // Whether macOS lets the child read this peer's signature depends on where
        // the executable lives, so that read is not what refuses it.
        assert_fd3_case(&image.path(), PEER_UNHARDENED, requirement, false).await;
    }

    #[derive(Clone, Copy, Debug)]
    enum CancelAt {
        Suspended,
        Release,
        Queued,
    }

    #[tokio::test]
    async fn dropping_start_reaps_at_each_handoff_without_waiting_on_the_runtime() {
        let image = TestImage::new();
        let path = image.path();
        for point in [CancelAt::Suspended, CancelAt::Release, CancelAt::Queued] {
            let mut fixture = fixture(PEER_OK);
            let spawned = observe_spawn(&mut fixture);
            let entered = Arc::new(Notify::new());
            let (unblock, wait) = mpsc::channel::<()>();
            let pause = Arc::new({
                let entered = entered.clone();
                let wait = Mutex::new(wait);
                move || {
                    entered.notify_one();
                    assert!(matches!(
                        wait.lock().unwrap().recv_timeout(BOUND),
                        Err(mpsc::RecvTimeoutError::Disconnected)
                    ));
                }
            });
            match point {
                CancelAt::Suspended => {
                    let record = fixture.on_spawn.take().unwrap();
                    fixture.on_spawn = Some(Arc::new(move |path, child| {
                        record(path, child);
                        pause();
                    }));
                }
                CancelAt::Release => fixture.on_release = Some(Arc::new(move |_| pause())),
                CancelAt::Queued => fixture.on_send = Some(Arc::new(move || pause())),
            }
            let launcher = AbilityHelperLauncher { fixture };
            let mut start = start_own_image(&launcher, &path);
            assert!(start
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending());
            timeout(BOUND, entered.notified())
                .await
                .unwrap_or_else(|_| panic!("launch did not reach {point:?}"));
            let (_, child) = spawned.lock().unwrap().take().unwrap();
            drop(start);
            drop(unblock);
            child.wait_until_reaped().await;
        }
    }

    #[tokio::test]
    async fn cancelled_reap_keeps_ownership_and_can_be_killed_then_awaited_again() {
        let image = TestImage::new();
        let mut fixture = fixture(PEER_OK);
        let spawned = observe_spawn(&mut fixture);
        let launcher = AbilityHelperLauncher { fixture };
        let path = image.path();
        let mut process = timeout(BOUND, start_own_image(&launcher, &path))
            .await
            .expect("the cancelled reap test timed out waiting for the PEER_OK helper to start")
            .expect("start the PEER_OK helper for the cancelled reap test");
        hello(process.as_mut()).await;
        let mut reap = process.reap();
        assert!(reap
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending());
        drop(reap);
        assert!(!process.has_exited().unwrap());

        process.kill().unwrap();
        timeout(BOUND, process.reap()).await.unwrap().unwrap();
        assert!(process.has_exited().unwrap());
        assert!(process.has_exited().unwrap());
        process.kill().unwrap();
        process.reap().await.unwrap();
        assert!(spawned.lock().unwrap().take().unwrap().1.reaped());
    }

    #[tokio::test]
    async fn try_wait_makes_exit_sticky_after_reaping() {
        let image = TestImage::new();
        let launcher = AbilityHelperLauncher {
            fixture: fixture(PEER_OK),
        };
        let path = image.path();
        let mut process = timeout(BOUND, start_own_image(&launcher, &path))
            .await
            .unwrap()
            .unwrap();
        hello(process.as_mut()).await;
        assert!(!process.has_exited().unwrap());
        process.channel().shutdown().await.unwrap();
        timeout(BOUND, async {
            while !process.has_exited().unwrap() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert!(process.has_exited().unwrap());
        process.kill().unwrap();
        process.reap().await.unwrap();
    }

    #[test]
    fn process_drop_reaps_with_and_without_a_runtime_context() {
        let image = TestImage::new();
        let path = image.path();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for inside_runtime in [true, false] {
            let mut fixture = fixture(PEER_OK);
            let spawned = observe_spawn(&mut fixture);
            let launcher = AbilityHelperLauncher { fixture };
            let mut process = Some(runtime.block_on(async {
                let mut process = timeout(BOUND, start_own_image(&launcher, &path))
                    .await
                    .unwrap()
                    .unwrap();
                hello(process.as_mut()).await;
                process
            }));
            let (_, child) = spawned.lock().unwrap().take().unwrap();
            if inside_runtime {
                runtime.block_on(async {
                    drop(process.take());
                });
            } else {
                drop(process.take());
            }
            runtime.block_on(child.wait_until_reaped());
        }
    }
}
