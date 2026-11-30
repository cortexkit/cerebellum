use super::acl_fixture::{set_acl, set_sddl, READ_EXECUTE};
use super::*;
use crate::pe_product::tests::fixture_versioned_image;
use std::fs::{self, OpenOptions};
use std::os::windows::fs::{symlink_file, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
};

#[test]
fn windows_namespace_withholds_on_nonempty_resource_policy() {
    use super::acl_fixture::fixture_descriptor;

    let empty = fixture_descriptor("D:(A;;FA;;;WD)").unwrap();
    require_no_resource_policy(&empty).unwrap();
    // A synthetic nonempty SACL tests the projected policy descriptor without
    // changing the host's central policy or needing security privilege.
    let nonempty = fixture_descriptor("D:(A;;FA;;;WD)S:(AU;SA;0x2;;;WD)").unwrap();
    assert!(
        require_no_resource_policy(&nonempty).is_err(),
        "nonempty policy descriptor was admitted"
    );
}

#[test]
fn windows_namespace_reads_a_native_resource_attribute_and_withholds() {
    use super::acl_fixture::fixture_descriptor;
    use windows_sys::Win32::Security::Authorization::SetSecurityInfo;
    use windows_sys::Win32::System::SystemServices::SYSTEM_RESOURCE_ATTRIBUTE_ACE_TYPE;

    let fixture = Fixture::new();
    let held = OpenOptions::new()
        .access_mode(READ_CONTROL)
        .share_mode(SHARE_ALL)
        .open(fixture.root.join(IMAGE))
        .unwrap();
    let token = impersonation_token().unwrap();
    assert_eq!(
        inspect_namespace_with(&token, &[], &held, true),
        InstallWritability::NotWritable
    );

    let attribute = fixture_descriptor(r#"S:(RA;;;;;WD;("Cerebellum.Test",TS,0,"probe"))"#)
        .unwrap_or_else(|error| {
            panic!(
                "resource attribute SDDL: {error} ({:?})",
                error.raw_os_error()
            )
        });
    let mut sacl = null_mut();
    let (mut present, mut defaulted) = (0, 0);
    // The RA-only descriptor owns the input ACL for the attempted write.
    assert_ne!(
        unsafe { GetSecurityDescriptorSacl(attribute.0, &mut present, &mut sacl, &mut defaulted) },
        0
    );
    assert!(present != 0 && !sacl.is_null());
    let status = unsafe {
        SetSecurityInfo(
            fixture.acl_handle(IMAGE).as_raw_handle(),
            SE_FILE_OBJECT,
            ATTRIBUTE_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            null(),
            sacl,
        )
    };
    println!("resource-attribute SetSecurityInfo: {status} ({status:#010x})");
    assert_eq!(
        status, 0,
        "SetSecurityInfo could not install the resource attribute: {status} ({status:#010x})"
    );

    // A scope-only read shows whether Windows returns the attribute even
    // when the query omits the resource-attribute flag.
    let scope_only =
        read_security_descriptor(&held, DACL_SUBJECT_INFORMATION | SCOPE_SECURITY_INFORMATION)
            .map(|descriptor| sacl_ace_types(&descriptor));
    println!("resource-attribute GetSecurityInfo scope-only ACE types: {scope_only:?}");
    let types = sacl_ace_types(&namespace_security_descriptor(&held).unwrap());
    println!("resource-attribute GetSecurityInfo namespace ACE types: {types:?}");
    assert_eq!(
        types.first(),
        Some(&SYSTEM_RESOURCE_ATTRIBUTE_ACE_TYPE),
        "the namespace GetSecurityInfo request omitted the installed resource attribute"
    );
    assert_eq!(
        inspect_namespace_with(&token, &[], &held, true),
        InstallWritability::Unknown,
        "a native resource attribute did not withhold"
    );
}

fn sacl_ace_types(descriptor: &SecurityDescriptor) -> Vec<u32> {
    let mut acl = null_mut();
    let (mut present, mut defaulted) = (0, 0);
    // The returned ACL and its ACEs borrow from the live descriptor.
    assert_ne!(
        unsafe { GetSecurityDescriptorSacl(descriptor.0, &mut present, &mut acl, &mut defaulted) },
        0
    );
    if present == 0 || acl.is_null() {
        return Vec::new();
    }
    (0..u32::from(unsafe { (*acl).AceCount }))
        .map(|index| {
            let mut ace = null_mut();
            assert_ne!(unsafe { GetAce(acl, index, &mut ace) }, 0);
            assert!(!ace.is_null());
            u32::from(unsafe { (*ace.cast::<ACE_HEADER>()).AceType })
        })
        .collect()
}

#[test]
fn windows_namespace_withholds_when_security_information_is_unreadable() {
    let fixture = Fixture::new();
    let held = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .open(fixture.root.join(IMAGE))
        .unwrap();
    let token = impersonation_token().unwrap();
    let error = namespace_security_descriptor(&held)
        .err()
        .expect("handle lacks READ_CONTROL");
    println!(
        "resource-attribute GetSecurityInfo on unreadable handle: {:?}",
        error.raw_os_error()
    );
    assert_eq!(
        inspect_namespace_with(&token, &[], &held, true),
        InstallWritability::Unknown,
        "an unreadable namespace request did not withhold"
    );
}

const APPLICATION: &str = "Application";
const IMAGE: &str = r"Application\chrome.exe";
const VERSION: &str = r"Application\143.1.55.706";
const DLL: &str = r"Application\143.1.55.706\chrome.dll";
const BROKEN: &str = r"Application\unreadable-acl.dll";

struct Fixture {
    root: PathBuf,
    user: String,
    acl_handles: Vec<(PathBuf, File)>,
}

impl Fixture {
    fn new() -> Self {
        Self::with_version_dir(true)
    }

    fn with_version_dir(version_dir: bool) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "ck-writability-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let mut fixture = Self {
            root: fs::canonicalize(root).unwrap(),
            user: crate::current_process_token_user_sid().unwrap(),
            acl_handles: Vec::new(),
        };
        fs::create_dir(fixture.root.join(APPLICATION)).unwrap();
        fixture.retain_acl_handle(APPLICATION);
        fs::write(fixture.root.join(IMAGE), fixture_versioned_image()).unwrap();
        fixture.retain_acl_handle(IMAGE);
        fixture.set(IMAGE, READ_EXECUTE);
        if version_dir {
            fs::create_dir(fixture.root.join(VERSION)).unwrap();
            fixture.retain_acl_handle(VERSION);
            fixture.file(DLL);
        }
        fixture
    }

    fn retain_acl_handle(&mut self, relative: impl AsRef<Path>) {
        let handle = OpenOptions::new()
            .access_mode(WRITE_DAC)
            .share_mode(SHARE_ALL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(self.root.join(relative.as_ref()))
            .unwrap();
        self.acl_handles
            .push((relative.as_ref().to_owned(), handle));
    }

    fn set(&self, relative: &str, rights: u32) {
        set_acl(self.acl_handle(relative), &self.user, rights).unwrap();
    }

    fn acl_handle(&self, relative: &str) -> &File {
        &self
            .acl_handles
            .iter()
            .find(|(path, _)| path == Path::new(relative))
            .unwrap()
            .1
    }

    fn file(&mut self, relative: &str) {
        fs::write(self.root.join(relative), b"fixture").unwrap();
        self.retain_acl_handle(relative);
        set_acl(
            &self.acl_handles.last().unwrap().1,
            &self.user,
            READ_EXECUTE,
        )
        .unwrap();
    }

    fn protect_directories(&self) {
        self.set(APPLICATION, READ_EXECUTE);
        self.set(VERSION, READ_EXECUTE);
    }

    fn measure(&self) -> InstallWritability {
        let image = HeldExecutable::open(&self.root.join(IMAGE)).unwrap();
        inspect_install(&image)
    }
}

#[test]
fn windows_namespace_access_check_matches_native_file_and_directory_opens() {
    use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;
    use windows_sys::Win32::Security::{ImpersonateLoggedOnUser, RevertToSelf};

    struct Impersonating;
    impl Drop for Impersonating {
        fn drop(&mut self) {
            // Reverting only changes the current test thread's security context.
            assert_ne!(unsafe { RevertToSelf() }, 0);
        }
    }

    let fixture = Fixture::with_version_dir(false);
    let user = &fixture.user;
    let token = impersonation_token().unwrap();
    let compare = |case: &str, relative: &str, right, token: &OwnedHandle, expected| {
        let path = fixture.root.join(relative);
        let directory = path.is_dir();
        let read = OpenOptions::new()
            .access_mode(READ_CONTROL)
            .share_mode(SHARE_ALL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&path)
            .unwrap();
        let predicted = namespace_access_check(token, &read, right).unwrap();
        let actual = {
            // Use the same subject as AccessCheck for one independent open.
            assert_ne!(unsafe { ImpersonateLoggedOnUser(token.as_raw_handle()) }, 0);
            let _impersonating = Impersonating;
            let mut options = OpenOptions::new();
            options.access_mode(right).share_mode(SHARE_ALL);
            if directory {
                options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
            }
            match options.open(&path) {
                Ok(_) => true,
                Err(error) => {
                    assert_eq!(
                        error.raw_os_error(),
                        Some(ERROR_ACCESS_DENIED as i32),
                        "{case}: {error}"
                    );
                    false
                }
            }
        };
        assert_eq!(actual, expected, "unexpected real-open fixture: {case}");
        assert_eq!(predicted, actual, "AccessCheck differs from open: {case}");
    };
    let set = |relative, sddl: &str| set_sddl(fixture.acl_handle(relative), sddl).unwrap();

    set(APPLICATION, &format!("D:P(A;;FA;;;{user})(A;OICIIO;0x{READ_EXECUTE:x};;;{user})(A;CIIO;0x4;;;{user})(A;OIIO;0x{FILE_GENERIC_WRITE:x};;;CO)"));
    // Create the file after setting the parent ACL so the kernel supplies the inherited ACEs.
    let inherited = r"Application\inherited.txt";
    let inherited_dir = r"Application\inherited-dir";
    File::create(fixture.root.join(inherited)).unwrap();
    fs::create_dir(fixture.root.join(inherited_dir)).unwrap();
    compare(
        "inherited file grant",
        inherited,
        FILE_READ_ATTRIBUTES,
        &token,
        true,
    );
    compare(
        "inherited directory grant",
        inherited_dir,
        FILE_ADD_SUBDIRECTORY,
        &token,
        true,
    );
    compare(
        "CREATOR OWNER substitution",
        inherited,
        FILE_WRITE_DATA,
        &token,
        true,
    );

    set(
        IMAGE,
        &format!("D:P(D;;0x2;;;AU)(A;;0x{READ_EXECUTE:x};;;{user})(A;;0x2;;;{user})"),
    );
    compare("deny before allow", IMAGE, FILE_WRITE_DATA, &token, false);
    set(
        IMAGE,
        &format!("D:P(A;;0x{READ_EXECUTE:x};;;{user})(A;;0x2;;;{user})(D;;0x2;;;AU)"),
    );
    compare("allow before deny", IMAGE, FILE_WRITE_DATA, &token, true);

    set(IMAGE, &format!("D:P(A;;0x{READ_EXECUTE:x};;;{user})"));
    compare("owner implicit WRITE_DAC", IMAGE, WRITE_DAC, &token, true);
    fixture.set(IMAGE, READ_EXECUTE);
    compare(
        "OWNER RIGHTS suppresses WRITE_DAC",
        IMAGE,
        WRITE_DAC,
        &token,
        false,
    );

    let deny_only = desktop_subject::tests::filter(true, false);
    fixture.set(IMAGE, READ_EXECUTE | FILE_WRITE_DATA);
    compare(
        "user grant survives a deny-only group",
        IMAGE,
        FILE_WRITE_DATA,
        &deny_only,
        true,
    );
    set(
        IMAGE,
        &format!("D:P(A;;0x{READ_EXECUTE:x};;;{user})(A;;0x2;;;WD)"),
    );
    compare(
        "deny-only group cannot grant",
        IMAGE,
        FILE_WRITE_DATA,
        &deny_only,
        false,
    );
    set(
        IMAGE,
        &format!("D:P(D;;0x2;;;WD)(A;;0x{READ_EXECUTE:x};;;{user})(A;;0x2;;;{user})"),
    );
    compare(
        "deny-only group can deny",
        IMAGE,
        FILE_WRITE_DATA,
        &deny_only,
        false,
    );
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let mut cleanup = Ok(());
        for (_, handle) in &self.acl_handles {
            cleanup = cleanup.and(set_acl(handle, &self.user, FILE_ALL_ACCESS));
        }
        self.acl_handles.clear();
        cleanup = cleanup.and(fs::remove_dir_all(&self.root));
        if !std::thread::panicking() {
            cleanup.unwrap();
        }
    }
}

#[test]
fn windows_install_writability_grant_on_directory_only() {
    let fixture = Fixture::new();
    fixture.protect_directories();
    assert_eq!(fixture.measure(), InstallWritability::NotWritable);
    // FILE_ADD_SUBDIRECTORY is deliberately not part of the file-entry mask.
    for path in [APPLICATION, VERSION] {
        fixture.set(path, READ_EXECUTE | FILE_ADD_SUBDIRECTORY);
        assert_eq!(fixture.measure(), InstallWritability::Writable);
        fixture.set(path, READ_EXECUTE);
    }
    assert_eq!(fixture.measure(), InstallWritability::NotWritable);
}

#[test]
fn windows_install_writability_grant_on_dll_only_and_rechecks_after_widening() {
    let fixture = Fixture::new();
    fixture.protect_directories();
    assert_eq!(fixture.measure(), InstallWritability::NotWritable);
    fixture.set(DLL, READ_EXECUTE | FILE_WRITE_DATA);
    assert_eq!(fixture.measure(), InstallWritability::Writable);
    fixture.set(DLL, READ_EXECUTE);
    assert_eq!(fixture.measure(), InstallWritability::NotWritable);
}

#[test]
fn windows_install_writability_grant_supersedes_a_check_error() {
    let mut fixture = Fixture::new();
    fixture.file(BROKEN);
    fixture.protect_directories();
    fixture.set(BROKEN, READ_EXECUTE & !READ_CONTROL);
    assert_eq!(fixture.measure(), InstallWritability::Unknown);
    // The error is in Application; the grant is found later in the version directory.
    fixture.set(DLL, READ_EXECUTE | FILE_WRITE_DATA);
    assert_eq!(fixture.measure(), InstallWritability::Writable);
}

#[test]
fn windows_install_writability_denial_and_check_error_is_unknown() {
    let mut fixture = Fixture::new();
    fixture.file(BROKEN);
    fixture.protect_directories();
    assert_eq!(fixture.measure(), InstallWritability::NotWritable);
    fixture.set(BROKEN, READ_EXECUTE & !READ_CONTROL);
    assert_eq!(fixture.measure(), InstallWritability::Unknown);
}

#[test]
fn windows_install_writability_truncated_enumeration_is_unknown() {
    let mut fixture = Fixture::new();
    // chrome.dll is already one of the version directory's entries.
    for index in 1..4096 {
        fixture.file(&format!(r"{VERSION}\entry-{index:04}.dll"));
    }
    fixture.protect_directories();
    assert_eq!(fixture.measure(), InstallWritability::NotWritable);
    fixture.set(VERSION, READ_EXECUTE | FILE_ADD_FILE);
    fixture.file(&format!(r"{VERSION}\zzz-last.dll"));
    fixture.set(VERSION, READ_EXECUTE);
    assert_eq!(fixture.measure(), InstallWritability::Unknown);
}

#[test]
fn windows_install_writability_missing_version_directory_is_unknown() {
    let fixture = Fixture::with_version_dir(false);
    fixture.set(APPLICATION, READ_EXECUTE);
    assert_eq!(fixture.measure(), InstallWritability::Unknown);
    fixture.set(APPLICATION, READ_EXECUTE | FILE_ADD_SUBDIRECTORY);
    assert_eq!(fixture.measure(), InstallWritability::Writable);
}

#[test]
fn windows_install_writability_checks_reparse_entry_not_target() {
    let mut fixture = Fixture::new();
    let target = fixture.root.join("outside.dll");
    fs::write(&target, b"fixture").unwrap();
    let relative = r"Application\symbolic.dll";
    symlink_file(&target, fixture.root.join(relative)).unwrap();
    fixture.retain_acl_handle(relative);
    fixture.set(relative, READ_EXECUTE);
    fixture.protect_directories();
    assert_eq!(fixture.measure(), InstallWritability::NotWritable);
    fixture.set(relative, READ_EXECUTE | WRITE_DAC);
    assert_eq!(fixture.measure(), InstallWritability::Writable);
}

#[test]
fn windows_desktop_writability_reads_executable_and_direct_load_directory() {
    const SIBLING: &str = r"Application\sibling.dll";
    let mut fixture = Fixture::new();
    fixture.file(SIBLING);
    fixture.protect_directories();
    let image = crate::lock_image_file(&fixture.root.join(IMAGE)).unwrap();
    let reporting = |executable, load_directory| ImageWritability {
        executable,
        load_directory,
    };
    use InstallWritability::{NotWritable, Unknown, Writable};
    assert_eq!(
        image.image_writability(),
        reporting(NotWritable, NotWritable)
    );
    fixture.set(IMAGE, READ_EXECUTE | FILE_WRITE_DATA);
    assert_eq!(image.image_writability(), reporting(Writable, Writable));
    fixture.set(IMAGE, READ_EXECUTE);
    fixture.set(SIBLING, READ_EXECUTE | FILE_APPEND_DATA);
    assert_eq!(image.image_writability(), reporting(NotWritable, Writable));
    fixture.set(SIBLING, READ_EXECUTE & !READ_CONTROL);
    assert_eq!(image.image_writability(), reporting(NotWritable, Unknown));
    fixture.set(APPLICATION, READ_EXECUTE | FILE_DELETE_CHILD);
    assert_eq!(image.image_writability(), reporting(NotWritable, Writable));
    fixture.set(SIBLING, READ_EXECUTE);
    fixture.set(APPLICATION, READ_EXECUTE & !READ_CONTROL);
    assert_eq!(image.image_writability(), reporting(NotWritable, Unknown));
}

const PATH_ROOT: &str = "";

fn namespace_fixture() -> Fixture {
    let mut fixture = Fixture::with_version_dir(false);
    fixture.retain_acl_handle(PATH_ROOT);
    fixture.set(PATH_ROOT, READ_EXECUTE);
    fixture.set(APPLICATION, READ_EXECUTE);
    fixture
}

fn namespace_fact(fixture: &Fixture, token: &OwnedHandle, executable: bool) -> InstallWritability {
    namespace_fact_with(fixture, token, executable, inspect_namespace_with)
}

fn namespace_fact_with(
    fixture: &Fixture,
    token: &OwnedHandle,
    executable: bool,
    inspect: fn(&OwnedHandle, &[File], &File, bool) -> InstallWritability,
) -> InstallWritability {
    let open_directory = |component| {
        OpenOptions::new()
            .access_mode(READ_CONTROL)
            .share_mode(SHARE_ALL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(fixture.root.join(component))
            .unwrap()
    };
    let ancestors = [open_directory(PATH_ROOT), open_directory(APPLICATION)];
    let leaf = crate::lock_image_file(&fixture.root.join(IMAGE)).unwrap();
    inspect(token, &ancestors, leaf.read_only_handle(), executable)
}

#[test]
fn windows_image_and_catalog_namespace_reject_an_unbound_subject() {
    let fixture = namespace_fixture();
    fixture.set(IMAGE, READ_EXECUTE | FILE_WRITE_DATA);
    let token = desktop_subject::tests::filter(true, false);
    for executable in [true, false] {
        assert_eq!(
            namespace_fact(&fixture, &token, executable),
            InstallWritability::Writable
        );
        assert_eq!(
            namespace_fact_with(&fixture, &token, executable, inspect_namespace_as_desktop),
            InstallWritability::Unknown,
            "namespace rights accepted with an unbound subject"
        );
    }
}

#[test]
fn windows_signer_path_allows_add_subdirectory_on_a_higher_ancestor() {
    let fixture = namespace_fixture();
    let token = impersonation_token().unwrap();
    fixture.set(PATH_ROOT, READ_EXECUTE | FILE_ADD_SUBDIRECTORY);
    assert_eq!(
        namespace_fact(&fixture, &token, true),
        InstallWritability::NotWritable,
        "creating an unrelated directory is not redirection"
    );
}

#[test]
fn windows_signer_path_reads_ancestor_delete_child_and_child_delete() {
    let fixture = namespace_fixture();
    let token = impersonation_token().unwrap();
    for (component, rights) in [(PATH_ROOT, FILE_DELETE_CHILD), (APPLICATION, DELETE)] {
        fixture.set(component, READ_EXECUTE | rights);
        assert_eq!(
            namespace_fact(&fixture, &token, true),
            InstallWritability::Writable,
            "replacement rights at {component:?}: {rights:#x}"
        );
        fixture.set(component, READ_EXECUTE);
    }
}

#[test]
fn windows_signer_path_reads_security_changes_on_each_component() {
    let fixture = namespace_fixture();
    let token = impersonation_token().unwrap();
    for component in [PATH_ROOT, APPLICATION, IMAGE] {
        for right in [WRITE_DAC, WRITE_OWNER] {
            fixture.set(component, READ_EXECUTE | right);
            assert_eq!(
                namespace_fact(&fixture, &token, true),
                InstallWritability::Writable,
                "security changes at {component:?}: {right:#x}"
            );
            fixture.set(component, READ_EXECUTE);
        }
    }
}

#[test]
fn windows_signer_path_reads_each_leaf_write_right() {
    let fixture = namespace_fixture();
    let token = impersonation_token().unwrap();
    for right in [
        FILE_WRITE_DATA,
        FILE_APPEND_DATA,
        FILE_WRITE_EA,
        FILE_WRITE_ATTRIBUTES,
        DELETE,
        WRITE_DAC,
        WRITE_OWNER,
    ] {
        fixture.set(IMAGE, READ_EXECUTE | right);
        assert_eq!(
            namespace_fact(&fixture, &token, true),
            InstallWritability::Writable,
            "leaf write right {right:#x}"
        );
        fixture.set(IMAGE, READ_EXECUTE);
    }
}

#[test]
fn windows_signer_path_withholds_dll_planting_in_the_executable_directory() {
    let fixture = namespace_fixture();
    let token = impersonation_token().unwrap();
    for right in [FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY] {
        fixture.set(APPLICATION, READ_EXECUTE | right);
        assert_eq!(
            namespace_fact(&fixture, &token, true),
            InstallWritability::Writable,
            "executable directory right {right:#x}"
        );
        assert_eq!(
            namespace_fact(&fixture, &token, false),
            InstallWritability::NotWritable,
            "a catalog data file does not load DLLs from its folder"
        );
    }
}

#[test]
fn windows_filtered_token_withholds_a_signed_copy_in_an_add_file_directory() {
    use crate::image_namespace::diagnostics::filtered_writability;
    use crate::writability::namespace_diagnostics::browser_impersonation_token;

    let fixture = namespace_fixture();
    let signed = crate::windows_system_directory().unwrap().join("cmd.exe");
    let original = crate::lock_image_file(&signed).unwrap();
    let namespace = original.device_namespace().unwrap();
    let candidates = namespace.catalog_matches().unwrap();
    assert!(
        candidates.iter().any(|member| {
            member.catalog_namespace().is_ok_and(|catalog| {
                matches!(
                    namespace.catalog_facts(member, &catalog),
                    Ok(crate::AuthenticodeFacts::Signer(_))
                )
            })
        }),
        "system fixture must have a signed catalog reading"
    );
    let token = browser_impersonation_token().unwrap();
    fixture.set(APPLICATION, READ_EXECUTE | FILE_ADD_FILE);
    fixture.set(IMAGE, FILE_ALL_ACCESS);
    fs::write(fixture.root.join(IMAGE), fs::read(&signed).unwrap()).unwrap();
    fixture.set(IMAGE, READ_EXECUTE);
    assert_eq!(
        namespace_fact(&fixture, &token, true),
        InstallWritability::Writable,
        "filtered token can add a file next to the signed copy"
    );
    let copy = crate::lock_image_file(&fixture.root.join(IMAGE)).unwrap();
    let copy_namespace = copy.device_namespace().unwrap();
    assert_eq!(
        filtered_writability(&copy_namespace, &token, true),
        InstallWritability::Writable
    );
}
