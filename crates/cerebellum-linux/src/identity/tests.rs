use super::*;
use std::io::Write;
use std::os::unix::fs::symlink;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

pub(super) struct Scratch(pub(super) PathBuf);

thread_local! {
    pub(super) static BTRFS_FIXTURE_DEVICE: std::cell::Cell<Option<Device>> = const { std::cell::Cell::new(None) };
}

impl Scratch {
    pub(super) fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = Path::new("/tmp").join(format!(
            "ck-k1-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn procfs_reads_nstgid_without_accepting_a_missing_or_ambiguous_field() {
    let scratch = Scratch::new();
    fs::create_dir(scratch.0.join("self")).unwrap();
    let status = scratch.0.join("self/status");
    let procfs = Procfs(open_path(&scratch.0).unwrap());
    for (bytes, ids) in [
        (
            b"Name:\t\xff\nNStgid:\t51\nNSpid:\t52\n".as_slice(),
            vec![51],
        ),
        (b"NStgid:\t51\t3\n", vec![51, 3]),
    ] {
        fs::write(&status, bytes).unwrap();
        assert_eq!(procfs.read_thread_group_ids().unwrap(), ids);
    }
    for invalid in [
        b"NSpid:\t51\n".as_slice(),
        b"NStgid:\t51\nNStgid:\t51\n",
        b"NStgid:\t51\tunknown\n",
    ] {
        fs::write(&status, invalid).unwrap();
        assert_eq!(
            procfs.read_thread_group_ids().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}

#[test]
fn identity_reader_requires_both_initial_namespace_id_maps() {
    let initial = b"         0          0 4294967295\n";
    assert!(IdentityReader::with_id_maps(initial, initial).is_ok());
    for other in [
        b"0 1000 1\n".as_slice(),
        b"0 0 4294967294\n",
        b"0 0 4294967295\n1 1000 1\n",
        b"0\n0 4294967295\n",
        b"",
    ] {
        assert!(matches!(
            IdentityReader::with_id_maps(other, initial),
            Err(AppIdentityUnproven)
        ));
        assert!(matches!(
            IdentityReader::with_id_maps(initial, other),
            Err(AppIdentityUnproven)
        ));
    }
}

#[test]
fn identity_reader_attempt_has_independent_state() {
    let shared = IdentityReader::new().unwrap();
    let _shared_packages = shared.packages.lock().unwrap();
    let _shared_digests = shared.digests.lock().unwrap();

    let attempt = IdentityReader::new().unwrap();
    assert!(attempt.packages.try_lock().is_ok());
    assert!(attempt.digests.try_lock().is_ok());
}

#[test]
fn flatpak_markers_refuse_before_the_executable_is_opened() {
    let scratch = Scratch::new();
    let root = scratch.0.join("root");
    fs::create_dir(&root).unwrap();
    let root_fd = open_path(&root).unwrap();
    let proc = ProcessDirectory {
        pid: 1,
        dir: open_path(&scratch.0).unwrap(),
    };
    fs::write(scratch.0.join("cgroup"), b"0::/user.slice/ordinary.scope\n").unwrap();
    assert_eq!(check_flatpak(&proc, &root_fd), Ok(()));
    fs::write(
        root.join(".flatpak-info"),
        b"not trusted, only a refusal marker",
    )
    .unwrap();
    assert_eq!(check_flatpak(&proc, &root_fd), Err(FlatpakApp));
    fs::remove_file(root.join(".flatpak-info")).unwrap();
    fs::write(
        scratch.0.join("cgroup"),
        b"0::/user.slice/app-flatpak-org.example.Fixture.scope\n",
    )
    .unwrap();
    assert_eq!(check_flatpak(&proc, &root_fd), Err(FlatpakApp));
    // Without its control group nothing says what kind of app it is.
    fs::remove_file(scratch.0.join("cgroup")).unwrap();
    assert_eq!(check_flatpak(&proc, &root_fd), Err(AppIdentityUnproven));
}

#[test]
fn flatpak_markers_use_the_same_process_directory_as_generation() {
    let scratch = Scratch::new();
    let pid = std::process::id();
    let slot = scratch.0.join(pid.to_string());
    fs::create_dir_all(slot.join("root")).unwrap();
    fs::copy("/proc/self/stat", slot.join("stat")).unwrap();
    fs::write(
        slot.join("cgroup"),
        b"0::/app-flatpak-org.example.Fixture.scope\n",
    )
    .unwrap();
    let proc = ProcessDirectory {
        pid,
        dir: open_path(&slot).unwrap(),
    };
    let generation = proc.generation().unwrap();
    fs::rename(&slot, scratch.0.join("previous")).unwrap();
    fs::create_dir_all(slot.join("root")).unwrap();
    fs::write(slot.join("cgroup"), b"0::/ordinary.scope\n").unwrap();
    let root = proc
        .open_entry(c"root", libc::O_PATH | libc::O_DIRECTORY)
        .unwrap();
    assert_eq!(proc.generation(), Ok(generation));
    assert_eq!(check_flatpak(&proc, &root), Err(FlatpakApp));
}

#[test]
fn descriptor_hashes_the_original_file_and_never_rehashes_an_unchanged_key() {
    let scratch = Scratch::new();
    let path = scratch.0.join("fixture");
    fs::write(&path, b"abc").unwrap();
    let reader = IdentityReader::new().unwrap();
    let mut first = File::open(&path).unwrap();
    let first_key = image_key(&first.metadata().unwrap());
    let hash = |file: &mut File, image| {
        reader.digest_with_readings(
            file,
            image,
            Algorithm::Sha256,
            Some(CacheMountId::Unique(20)),
            Some(7),
        )
    };
    let first_sum = hash(&mut first, first_key).unwrap();
    assert_eq!(
        first_sum,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    let mut unchanged = File::open(&path).unwrap();
    assert_eq!(hash(&mut unchanged, first_key).unwrap(), first_sum);
    assert_eq!(unchanged.stream_position().unwrap(), 0);
    assert_eq!(reader.digests.lock().unwrap().hashes, 1);
    fs::write(scratch.0.join("replacement"), b"def").unwrap();
    fs::rename(scratch.0.join("replacement"), &path).unwrap();
    assert_eq!(
        check_exe(&path, &first.metadata().unwrap()),
        Err(ImageReplacedSinceLaunch)
    );
    let mut replacement = File::open(path).unwrap();
    let replacement_key = image_key(&replacement.metadata().unwrap());
    assert_ne!(hash(&mut replacement, replacement_key).unwrap(), first_sum);
    assert_eq!(reader.digests.lock().unwrap().hashes, 2);
}

#[test]
fn in_place_rewrite_with_restored_mtime_invalidates_the_digest_cache() {
    let scratch = Scratch::new();
    let path = scratch.0.join("fixture");
    fs::write(&path, b"abc").unwrap();
    let reader = IdentityReader::new().unwrap();
    let mut file = File::options().read(true).write(true).open(path).unwrap();
    let original = file.metadata().unwrap();
    let original_key = image_key(&original);
    let checksum = |file: &mut File, image| {
        reader.digest_with_readings(
            file,
            image,
            Algorithm::Md5,
            Some(CacheMountId::Unique(20)),
            Some(7),
        )
    };
    let package_checksum = "900150983cd24fb0d6963f7d28e17f72";
    assert_eq!(checksum(&mut file, original_key).unwrap(), package_checksum);
    assert_eq!(checksum(&mut file, original_key).unwrap(), package_checksum);
    assert_eq!(reader.digests.lock().unwrap().hashes, 1);

    // Let the filesystem clock tick before changing bytes without replacing the inode.
    std::thread::sleep(Duration::from_millis(25));
    file.seek(SeekFrom::Start(0)).unwrap();
    file.write_all(b"def").unwrap();
    file.set_times(std::fs::FileTimes::new().set_modified(original.modified().unwrap()))
        .unwrap();
    let updated = image_key(&file.metadata().unwrap());
    assert_ne!(updated.ctime, original_key.ctime);
    assert_eq!(
        ImageKey {
            ctime: original_key.ctime,
            ..updated
        },
        original_key
    );
    assert_ne!(checksum(&mut file, updated).unwrap(), package_checksum);
    assert_eq!(reader.digests.lock().unwrap().hashes, 2);
}

#[test]
fn digest_cache_does_not_alias_a_different_mount_or_inode_generation() {
    let scratch = Scratch::new();
    let path = scratch.0.join("fixture");
    fs::write(&path, b"abc").unwrap();
    let reader = IdentityReader::new().unwrap();
    let mut file = File::open(path).unwrap();
    let image = image_key(&file.metadata().unwrap());
    for (mount, generation) in [
        (CacheMountId::Unique(1), 2),
        (CacheMountId::Unique(2), 2),
        (CacheMountId::Unique(2), 3),
        (CacheMountId::Legacy(2), 3),
    ] {
        reader
            .digest_with_readings(
                &mut file,
                image,
                Algorithm::Sha256,
                Some(mount),
                Some(generation),
            )
            .unwrap();
    }
    assert_eq!(reader.digests.lock().unwrap().hashes, 4);
}

#[test]
fn digest_cache_is_bypassed_without_mount_id_or_inode_generation() {
    let scratch = Scratch::new();
    let path = scratch.0.join("fixture");
    fs::write(&path, b"abc").unwrap();
    let reader = IdentityReader::new().unwrap();
    let mut file = File::open(path).unwrap();
    let image = image_key(&file.metadata().unwrap());
    for (mount, generation) in [(None, Some(2)), (Some(CacheMountId::Unique(2)), None)] {
        for _ in 0..2 {
            reader
                .digest_with_readings(&mut file, image, Algorithm::Sha256, mount, generation)
                .unwrap();
        }
    }
    let cache = reader.digests.lock().unwrap();
    assert_eq!(cache.hashes, 4);
    assert!(cache.values.is_empty());
}

#[test]
fn digest_mount_id_prefers_unique_and_falls_back_to_legacy() {
    assert_eq!(
        cache_mount_id_from(|_| Some(42)),
        Some(CacheMountId::Unique(42))
    );
    assert_eq!(
        cache_mount_id_from(|mask| (mask == libc::STATX_MNT_ID).then_some(42)),
        Some(CacheMountId::Legacy(42))
    );
    assert_eq!(cache_mount_id_from(|_| None), None);
}

#[test]
fn executable_path_with_zero_inode_is_unverifiable() {
    assert_eq!(
        Mapping::parse(b"100-200 r-xp 0 00:2f 0 /home/u/x.so").unwrap_err(),
        ExecutableMappingUnverifiable
    );
}

#[test]
fn mapping_parser_distinguishes_unlinked_injected_and_anonymous_mappings() {
    let cases: &[(&[u8], Refusal)] = &[
        (
            b"100-200 r-xp 0000 08:03 9 /lib/libfoo.so (deleted)",
            ImageReplacedSinceLaunch,
        ),
        (
            b"100-200 r-xp 0000 00:01 9 /memfd:loader (deleted)",
            ExecutableMappingUnverifiable,
        ),
        (
            b"100-200 r-xp 0000 08:03 9 /lib/foo\\012bar",
            ExecutableMappingUnverifiable,
        ),
        (b"100-200 r-xp 0000 08:03 9", ExecutableMappingUnverifiable),
    ];
    for (line, reason) in cases {
        assert_eq!(Mapping::parse(line).unwrap_err(), *reason);
    }
    assert!(Mapping::parse(b"100-200 r-xp 0000 00:00 0 [vdso]")
        .unwrap()
        .is_none());
    assert!(Mapping::parse(b"100-200 r--p 0000 08:03 9 /lib/foo")
        .unwrap()
        .is_none());
    let mapping = Mapping::parse(b"100-200 r-xp 0000 08:0f 9            /usr/lib/a library.so")
        .unwrap()
        .unwrap();
    assert_eq!(
        (mapping.dev, mapping.ino, mapping.path),
        ((8, 15), 9, b"/usr/lib/a library.so".as_slice())
    );
}

#[test]
fn daemon_maps_distinguish_replaced_library_from_other_integrity_errors() {
    let replaced = b"100-200 r-xp 0000 08:03 9 /usr/lib/libfixture.so.1 (deleted)";
    let saw = std::cell::Cell::new(false);
    let protected_replacement = |mapping: &Mapping<'_>| {
        saw.set(true);
        assert_eq!(
            mapping.deleted_library_path(),
            Some(Path::new("/usr/lib/libfixture.so.1"))
        );
        Ok(())
    };
    assert_eq!(
        check_mappings(replaced, false, protected_replacement),
        Err(ImageReplacedSinceLaunch)
    );
    assert!(!saw.get());
    assert_eq!(
        check_mappings(replaced, true, protected_replacement),
        Ok(true)
    );
    assert!(saw.get());

    let mut broken = replaced.to_vec();
    broken.extend_from_slice(b"\n200-300 r-xp 0000 00:01 9 /memfd:other");
    assert_eq!(
        check_mappings(&broken, true, protected_replacement),
        Err(ExecutableMappingUnverifiable)
    );
    assert_eq!(
        check_mappings(replaced, true, |_| Err(ImageReplacedSinceLaunch)),
        Err(ImageReplacedSinceLaunch)
    );

    for path in [
        "/usr/bin/app",
        "/tmp/libfixture.so",
        "/usr/lib/../src/libfixture.so",
    ] {
        let line = format!("100-200 r-xp 0000 08:03 9 {path} (deleted)");
        let mapping = Mapping::read_with_deleted(line.as_bytes(), true)
            .unwrap()
            .unwrap();
        assert_eq!(mapping.deleted_library_path(), None);
    }
    let mut header = [0; 18];
    header[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    header[16] = 3;
    assert!(shared_elf(&header));
    header[16] = 2;
    assert!(!shared_elf(&header));
}

#[test]
fn path_walk_resolves_absolute_and_relative_symlinks_inside_the_process_root() {
    let scratch = Scratch::new();
    let root = open_path(&scratch.0).unwrap();
    fs::create_dir(scratch.0.join("lib")).unwrap();
    fs::write(scratch.0.join("lib/file"), b"fixture").unwrap();
    symlink("/lib", scratch.0.join("absolute")).unwrap();
    symlink("../../../../lib/file", scratch.0.join("lib/relative")).unwrap();
    symlink("/proc/self/exe", scratch.0.join("escape")).unwrap();
    let expected = fs::metadata(scratch.0.join("lib/file")).unwrap();
    for path in ["/absolute/file", "/lib/relative"] {
        let opened = walk(&root, Path::new(path), false).unwrap();
        assert!(same_file(&expected, &opened.metadata().unwrap()));
    }
    assert!(walk(&root, Path::new("/escape"), false).is_err());
}

#[test]
fn mountinfo_records_use_ids_and_deny_non_block_filesystems_even_with_dev_sources() {
    let overlay = Mount::parse(b"50 1 0:40 / / rw - overlay /dev/sda1 rw").unwrap();
    let fuse = Mount::parse(b"51 50 0:42 / /mnt/lib\\040test rw - fuseblk /dev/sda1 rw").unwrap();
    let snap =
        Mount::parse(b"52 50 7:2 / /snap/fixture/123 ro,nodev - squashfs /dev/loop2 ro").unwrap();
    assert!(!overlay.trusted(&HashMap::new()));
    assert!(!fuse.trusted(&HashMap::new()));
    assert_eq!(fuse.target, Path::new("/mnt/lib test"));
    let mut mounts = Mounts {
        namespace: File::open("/proc/self/ns/mnt").unwrap(),
        host: HashMap::from([(50, overlay)]),
        private: HashMap::new(),
    };
    assert!(owned_mount_namespace(&mounts.namespace).unwrap());
    assert!(mounts.record(52).is_none());
    mounts.private.insert(52, snap);
    assert_eq!(mounts.record(52).unwrap().dev, (7, 2));
    assert_eq!(mounts.record(50).unwrap().fs_type, "overlay");
}

fn fixed_source() -> mount_source::BlockSource {
    mount_source::BlockSource {
        removable: false,
        loop_backing: None,
    }
}

#[test]
fn mount_source_refuses_nosuid_even_on_a_fixed_disk() {
    let mount = Mount::parse(b"50 1 8:1 / /mnt rw,nodev,nosuid - ext4 /dev/sda1 rw").unwrap();
    assert!(!mount.trusted_source(&fixed_source(), false, |_| true));
}

#[test]
fn mount_source_refuses_partition_of_a_removable_disk() {
    let scratch = Scratch::new();
    let disk = scratch.0.join("sda");
    let part = disk.join("sda1");
    fs::create_dir_all(&part).unwrap();
    let mount = Mount::parse(b"50 1 8:1 / /mnt rw - ext4 /dev/sda1 rw").unwrap();
    for (value, expected) in [(b"0\n", true), (b"1\n", false)] {
        fs::write(disk.join("removable"), value).unwrap();
        let source = mount_source::BlockSource::read_at(&part, &scratch.0).unwrap();
        assert_eq!(mount.trusted_source(&source, false, |_| true), expected);
    }
}

#[test]
fn mount_source_refuses_non_snap_loops() {
    let scratch = Scratch::new();
    fs::create_dir_all(scratch.0.join("loop0/loop")).unwrap();
    fs::write(scratch.0.join("loop0/removable"), b"0\n").unwrap();
    fs::write(
        scratch.0.join("loop0/loop/backing_file"),
        b"/home/u/disk.img\n",
    )
    .unwrap();
    let source = mount_source::BlockSource::read_at(&scratch.0.join("loop0"), &scratch.0).unwrap();
    let mount = Mount::parse(b"50 1 7:0 / /mnt ro - squashfs /dev/loop0 ro").unwrap();
    assert!(
        !mount.trusted_source(&source, false, |backing| mount.snap_loop(
            (7, 0),
            backing,
            &HashMap::new(),
            |_| true,
        ))
    );
}

fn snap_host_mounts() -> HashMap<u64, Mount> {
    let canonical =
        Mount::parse(b"51 1 7:0 / /snap/fixture/123 ro,nodev - squashfs /dev/loop0 ro").unwrap();
    HashMap::from([(canonical.id, canonical)])
}

const SNAP_BACKING: &str = "/var/lib/snapd/snaps/fixture_123.snap";

#[test]
fn readonly_snap_alias_uses_the_proven_canonical_host_loop() {
    let alias = Mount::parse(b"52 1 7:0 /usr /usr ro,nodev - squashfs /dev/loop0 ro").unwrap();
    let host = snap_host_mounts();
    assert!(
        alias.snap_loop((7, 0), Path::new(SNAP_BACKING), &host, |mount| mount.id
            == 51)
    );
    assert!(!alias.snap_loop((7, 0), Path::new(SNAP_BACKING), &host, |_| false));
    assert!(
        !alias.snap_loop((7, 0), Path::new("/home/u/fixture_123.snap"), &host, |_| {
            true
        })
    );
}

#[test]
fn snap_alias_without_a_matching_host_loop_is_refused() {
    let alias = Mount::parse(b"52 1 7:1 /usr /usr ro,nodev - squashfs /dev/loop1 ro").unwrap();
    assert!(
        !alias.snap_loop((7, 1), Path::new(SNAP_BACKING), &snap_host_mounts(), |_| {
            true
        })
    );
}

#[test]
fn writable_alias_of_a_proven_snap_loop_is_refused() {
    let alias = Mount::parse(b"52 1 7:0 /usr /usr rw,nodev - squashfs /dev/loop0 ro").unwrap();
    assert!(
        !alias.snap_loop((7, 0), Path::new(SNAP_BACKING), &snap_host_mounts(), |_| {
            true
        })
    );
}

#[test]
fn verified_basename_blocks_proxy_interpreter_and_operator_images() {
    for name in ["xdg-dbus-proxy", "bwrap"] {
        assert_eq!(
            check_basename(&Path::new("/usr/bin").join(name)),
            Err(AppIdentityUnproven)
        );
    }
    for path in [
        "/usr/bin/python3.12",
        "/lib64/ld-linux-x86-64.so.2",
        "/usr/lib/electron1/helper",
        "/usr/lib/wine/wine64-preloader",
        "/usr/local/bin/bun",
        "/usr/bin/mono-sgen",
        "/usr/bin/cjs",
        "/usr/bin/cjs-console",
        "/usr/bin/pypy3",
        "/usr/bin/pypy3.12",
        "/usr/bin/zenity",
        "/usr/bin/kdialog",
        "/usr/bin/yad",
    ] {
        assert_eq!(check_basename(Path::new(path)), Err(InterpreterHostedImage));
    }
    for path in [
        "/usr/libexec/polkit-1/helper",
        "/usr/bin/xdg-desktop-portal-gtk",
        "/usr/bin/pinentry-gtk",
        "/usr/bin/gnome-shell",
        "/usr/bin/kwin_wayland",
        "/usr/bin/cinnamon",
        "/usr/bin/alfonso",
        // They ask for the administrator password.
        "/usr/libexec/xfce-polkit",
        "/usr/libexec/budgie-desktop/budgie-polkit-dialog",
        "/usr/libexec/policykit-1-pantheon/io.elementary.desktop.agent-polkit",
        "/usr/lib/x86_64-linux-gnu/ukui-polkit/polkit-ukui-authentication-agent-1",
        "/opt/deepin/dde-polkit-agent",
        "/usr/bin/lxqt-sudo",
        "/usr/lib/x86_64-linux-gnu/libexec/kf6/kdesu",
        "/usr/libexec/hyprpolkitagent",
        "/usr/libexec/soteria",
        "/usr/bin/cosmic-osd",
    ] {
        assert_eq!(check_basename(Path::new(path)), Err(OperatorAppBlocked));
    }
    assert_eq!(check_basename(Path::new("/usr/bin/sleep")), Ok(()));
}

pub(super) fn require_hosted_runner() {
    assert_eq!(std::env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
    assert_eq!(
        std::env::var("RUNNER_ENVIRONMENT").as_deref(),
        Ok("github-hosted")
    );
    assert_eq!(crate::bridge::read_effective_uid(), 0);
    // Fail before touching mounts unless unshare already put the test binary
    // in a namespace separate from the VM's init process.
    assert!(!same_file(
        &fs::metadata("/proc/self/ns/mnt").unwrap(),
        &fs::metadata("/proc/1/ns/mnt").unwrap()
    ));
}

pub(super) fn checked(command: &mut Command) {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{command:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

struct FixtureChild(Child);

impl Drop for FixtureChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn child_at(path: &Path, preload: Option<&Path>) -> FixtureChild {
    let mut command = Command::new("unshare");
    command.args([
        "--mount",
        "--propagation",
        "private",
        "--",
        "setpriv",
        "--reuid=65534",
        "--regid=65534",
        "--clear-groups",
        "env",
        "-i",
    ]);
    if let Some(lib) = preload {
        command.arg(format!("LD_PRELOAD={}", lib.display()));
    }
    let child = FixtureChild(command.arg(path).arg("60").spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(2);
    let proc = PathBuf::from(format!("/proc/{}", child.0.id()));
    // Waiting for maps also makes the negative preload case check a library
    // which the dynamic loader has actually mapped executable.
    while Instant::now() < deadline {
        if fs::read_link(proc.join("exe"))
            .as_deref()
            .is_ok_and(|exe| exe == path)
            && preload.is_none_or(|lib| {
                fs::read(proc.join("maps")).is_ok_and(|text| {
                    text.windows(lib.as_os_str().len())
                        .any(|field| field == lib.as_os_str().as_bytes())
                })
            })
        {
            return child;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("fixture did not reach exec: {path:?}");
}

pub(super) struct TestMount(pub(super) &'static str);

impl Drop for TestMount {
    fn drop(&mut self) {
        let _ = Command::new("umount").arg(self.0).status();
    }
}

#[test]
#[ignore = "ci: requires sudo, btrfs-progs, loop devices and a private mount namespace on GitHub-hosted Ubuntu"]
fn native_btrfs_private_namespace_and_package_upgrade() {
    require_hosted_runner();
    let scratch = Scratch::new();
    let image = scratch.0.join("btrfs.img");
    File::create(&image)
        .unwrap()
        .set_len(256 * 1024 * 1024)
        .unwrap();
    checked(Command::new("mkfs.btrfs").args(["-q", "-f"]).arg(&image));
    checked(
        Command::new("mount")
            .args(["-o", "loop"])
            .arg(&image)
            .arg("/mnt"),
    );
    let _mount = TestMount("/mnt");
    checked(Command::new("btrfs").args(["subvolume", "create", "/mnt/trusted"]));
    checked(Command::new("btrfs").args(["subvolume", "create", "/mnt/untrusted"]));

    let packaged = Path::new("/mnt/trusted/ck-fixture");
    let injected = Path::new("/mnt/untrusted/libfixture.so");
    fs::copy("/usr/bin/sleep", packaged).unwrap();
    let source = scratch.0.join("fixture.c");
    fs::write(&source, b"int ck_fixture(void) { return 0; }\n").unwrap();
    let lib = scratch.0.join("fixture.so");
    checked(
        Command::new("cc")
            .args(["-shared", "-fPIC", "-o"])
            .arg(&lib)
            .arg(&source),
    );
    fs::copy(&lib, injected).unwrap();
    std::os::unix::fs::chown(injected, Some(65534), Some(65534)).unwrap();
    let exe_meta = fs::metadata(packaged).unwrap();
    let lib_meta = fs::metadata(injected).unwrap();
    assert_eq!(
        exe_meta.ino(),
        lib_meta.ino(),
        "fixture must use coincident inode numbers"
    );
    assert_ne!(
        exe_meta.dev(),
        lib_meta.dev(),
        "subvolumes must have different st_dev"
    );

    fs::create_dir_all("/mnt/dpkg/info").unwrap();
    let write_status = |state| {
        fs::write("/mnt/dpkg/status", format!("Package: ck-fixture\nStatus: install ok installed\nArchitecture: amd64\n\nPackage: coreutils-fixture\nStatus: {state}\nArchitecture: amd64\n")).unwrap()
    };
    write_status("install ok installed");
    fs::write(
        "/mnt/dpkg/info/ck-fixture:amd64.list",
        b"/mnt/trusted/ck-fixture\n",
    )
    .unwrap();
    let checksum_file = "/mnt/dpkg/info/ck-fixture:amd64.md5sums";
    let record = || {
        let sum = hash::<Md5>(&mut File::open(packaged).unwrap()).unwrap();
        fs::write(checksum_file, format!("{sum}  mnt/trusted/ck-fixture\n")).unwrap();
    };
    record();
    fs::write("/mnt/dpkg/info/coreutils-fixture.list", b"/bin/sleep\n").unwrap();
    let host_sum = hash::<Md5>(&mut File::open("/usr/bin/sleep").unwrap()).unwrap();
    fs::write(
        "/mnt/dpkg/info/coreutils-fixture.md5sums",
        format!("{host_sum}  bin/sleep\n"),
    )
    .unwrap();
    checked(Command::new("mount").args(["--bind", "/mnt/dpkg", "/var/lib/dpkg"]));
    let _database = TestMount("/var/lib/dpkg");

    let reader = IdentityReader::new().unwrap();
    let original = child_at(packaged, None);
    let proc = PathBuf::from(format!("/proc/{}", original.0.id()));
    let exe_mount = mount_id(&File::open(proc.join("exe")).unwrap()).unwrap();
    assert!(
        !Mount::read(Path::new("/proc/self/mountinfo"))
            .unwrap()
            .contains_key(&exe_mount),
        "the target has a private mount id"
    );
    let records = Mount::read(Path::new("/proc/self/mountinfo")).unwrap();
    let fixture_mount = records
        .values()
        .find(|mount| mount.target == Path::new("/mnt"))
        .unwrap();
    let fixture_device = fixture_mount
        .source_device()
        .expect("btrfs fixture block device");
    assert!(mount_source::BlockSource::read(fixture_device)
        .unwrap()
        .loop_backing
        .is_some());
    assert!(!fixture_mount.trusted(&records));
    assert_eq!(
        reader.prove(original.0.id()),
        Err(ExecutableMappingUnverifiable)
    );
    BTRFS_FIXTURE_DEVICE.set(Some(fixture_device));
    assert_eq!(
        reader.prove(original.0.id()).unwrap().subject,
        "dpkg:ck-fixture"
    );
    assert_eq!(
        reader.prove(original.0.id()).unwrap().subject,
        "dpkg:ck-fixture"
    );
    assert_eq!(reader.digests.lock().unwrap().hashes, 1);
    let aliased = child_at(Path::new("/usr/bin/sleep"), None);
    assert_eq!(
        reader.prove(aliased.0.id()).unwrap().subject,
        "dpkg:coreutils-fixture"
    );
    write_status("hold ok installed");
    assert_eq!(
        reader.prove(aliased.0.id()).unwrap().subject,
        "dpkg:coreutils-fixture"
    );
    write_status("install ok unpacked");
    assert_eq!(reader.prove(aliased.0.id()), Err(AppIdentityUnproven));
    write_status("install ok installed");

    let tainted = child_at(packaged, Some(injected));
    let mappings = fs::read(format!("/proc/{}/maps", tainted.0.id())).unwrap();
    let mappings: Vec<_> = mappings
        .split(|b| *b == b'\n')
        .filter(|line| !line.is_empty())
        .filter_map(|line| Mapping::parse(line).unwrap())
        .collect();
    let mapped = |path: &Path| {
        mappings
            .iter()
            .find(|mapping| mapping.path == path.as_os_str().as_bytes())
            .unwrap()
    };
    assert_eq!(
        mapped(packaged).dev,
        mapped(injected).dev,
        "the maps device must coincide too"
    );
    assert_eq!(
        reader.prove(tainted.0.id()),
        Err(ExecutableMappingUnverifiable)
    );

    std::os::unix::fs::chown("/mnt/untrusted", Some(65534), Some(65534)).unwrap();
    let unowned = Path::new("/mnt/untrusted/ck-fixture");
    fs::copy(packaged, unowned).unwrap();
    std::os::unix::fs::chown(unowned, Some(65534), Some(65534)).unwrap();
    let local = child_at(unowned, None);
    let app = reader.prove(local.0.id()).unwrap();
    assert!(app.subject.starts_with("sha256:"));
    assert_eq!(app.path, unowned);

    fs::copy(packaged, "/mnt/trusted/next").unwrap();
    OpenOptions::new()
        .append(true)
        .open("/mnt/trusted/next")
        .unwrap()
        .write_all(b"next build")
        .unwrap();
    fs::rename("/mnt/trusted/next", packaged).unwrap();
    record();
    assert_eq!(reader.prove(original.0.id()), Err(ImageReplacedSinceLaunch));
    let upgraded = child_at(packaged, None);
    assert_eq!(
        reader.prove(upgraded.0.id()).unwrap().subject,
        "dpkg:ck-fixture"
    );
    fs::remove_file(checksum_file).unwrap();
    assert_eq!(
        reader.prove(upgraded.0.id()),
        Err(PackageChecksumUnavailable)
    );
    BTRFS_FIXTURE_DEVICE.set(None);
}

#[test]
#[ignore = "ci: requires sudo, squashfs-tools and loop devices on GitHub-hosted Ubuntu"]
fn native_snap_loop_requires_snapd_backing_and_suid_mount() {
    require_hosted_runner();
    const NAME: &str = "/snap/ck-identity-fixture";
    const REV: &str = "/snap/ck-identity-fixture/123";
    const BACKING: &str = "/var/lib/snapd/snaps/ck-identity-fixture_123.snap";
    struct SnapFiles;
    impl Drop for SnapFiles {
        fn drop(&mut self) {
            let _ = fs::remove_file(BACKING);
            let _ = fs::remove_dir_all(NAME);
        }
    }
    fs::create_dir_all("/snap").unwrap();
    fs::create_dir_all("/var/lib/snapd/snaps").unwrap();
    assert!(!Path::new(BACKING).exists());
    fs::create_dir(NAME).unwrap();
    let _files = SnapFiles;
    fs::create_dir(REV).unwrap();
    symlink("123", Path::new(NAME).join("current")).unwrap();
    let scratch = Scratch::new();
    fs::copy("/usr/bin/sleep", scratch.0.join("fixture")).unwrap();
    checked(
        Command::new("mksquashfs")
            .arg(&scratch.0)
            .arg(BACKING)
            .args(["-noappend", "-processors", "1"]),
    );
    checked(Command::new("mount").args(["-o", "loop,ro,nodev", BACKING, REV]));
    let _mount = TestMount(REV);
    let pid = ProcessDirectory::open(std::process::id()).unwrap();
    let path = Path::new(REV).join("fixture");
    let leaf = open_path(&path).unwrap();
    let root = open_path(Path::new("/")).unwrap();
    let mounts = Mounts::read(&pid).unwrap();
    let mount = mounts.trusted_mount(&leaf).unwrap();
    assert_eq!(
        snap_subject(&root, &path, mount, &mounts.host).unwrap(),
        "snap:ck-identity-fixture"
    );
    {
        checked(Command::new("mount").args(["--bind", REV, "/mnt"]));
        let _alias = TestMount("/mnt");
        let alias = open_path(Path::new("/mnt/fixture")).unwrap();
        let mounts = Mounts::read(&pid).unwrap();
        assert_eq!(
            mounts.trusted_mount(&alias).unwrap().target,
            Path::new("/mnt")
        );
    }
    std::os::unix::fs::chown(BACKING, Some(65534), None).unwrap();
    assert!(matches!(
        mounts.trusted_mount(&leaf),
        Err(ExecutableMappingUnverifiable)
    ));
    std::os::unix::fs::chown(BACKING, Some(0), None).unwrap();
    checked(Command::new("mount").args(["-o", "remount,ro,nodev,nosuid", REV]));
    let mounts = Mounts::read(&pid).unwrap();
    assert!(matches!(
        mounts.trusted_mount(&leaf),
        Err(ExecutableMappingUnverifiable)
    ));
}
