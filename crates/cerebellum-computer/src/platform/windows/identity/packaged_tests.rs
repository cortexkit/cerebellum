use super::*;

/// Scripted readings that record which ones the check asked for.
struct Script {
    starts: Vec<u64>,
    handle: Option<HandlePackage>,
    registration: Registration,
    location: Location<u32>,
    writable: bool,
    asked: Vec<&'static str>,
}

impl Script {
    /// Calculator as a Store package under `C:\Program Files\WindowsApps`,
    /// with directory identities standing in for file IDs.
    fn calculator() -> Self {
        Self {
            starts: vec![77],
            handle: Some(HandlePackage {
                full_name: "Microsoft.WindowsCalculator_11.2405.2.0_x64__8wekyb3d8bbwe".into(),
                application_user_model_id: "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into(),
            }),
            registration: Registration {
                full_name: "Microsoft.WindowsCalculator_11.2405.2.0_x64__8wekyb3d8bbwe".into(),
                family: "Microsoft.WindowsCalculator_8wekyb3d8bbwe".into(),
                publisher: "CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US".into(),
                display_name: "Windows Calculator".into(),
                publisher_display_name: "Microsoft Corporation".into(),
                signature_kind: SIGNATURE_KIND_STORE,
                development_mode: false,
                status_ok: true,
                external_location: false,
                mutable_location: false,
            },
            // C:\ = 1, Program Files = 2, WindowsApps = 3, install = 4.
            location: Location {
                roots: vec![3, 9],
                roots_complete: true,
                install_chain: vec![1, 2, 3, 4],
                image_chain: vec![1, 2, 3, 4],
                mutable_directory: None,
            },
            writable: false,
            asked: Vec::new(),
        }
    }

    fn run(&mut self) -> Result<Option<VerifiedPackage>, PackageCheckError> {
        verify_package(self)
    }
}

impl PackageReads for Script {
    type Id = u32;

    fn start_time(&mut self) -> Result<u64, PackageCheckError> {
        self.asked.push("start_time");
        let start = self.starts[0];
        if self.starts.len() > 1 {
            self.starts.remove(0);
        }
        Ok(start)
    }

    fn handle_package(&mut self) -> Result<Option<HandlePackage>, PackageCheckError> {
        self.asked.push("handle_package");
        Ok(self.handle.clone())
    }

    fn registration(&mut self, full_name: &str) -> Result<Registration, PackageCheckError> {
        self.asked.push("registration");
        assert_eq!(
            Some(full_name),
            self.handle.as_ref().map(|handle| handle.full_name.as_str()),
            "the registration must be looked up by the full name from the handle"
        );
        Ok(self.registration.clone())
    }

    fn location(&mut self, _: &Registration) -> Result<Location<u32>, PackageCheckError> {
        self.asked.push("location");
        Ok(self.location.clone())
    }

    fn files_writable(&mut self, install_index: usize) -> Result<bool, PackageCheckError> {
        self.asked.push("files_writable");
        assert_eq!(
            self.location.image_chain.get(install_index),
            self.location.install_chain.last(),
            "the writability check must name the install directory's place in the image chain"
        );
        Ok(self.writable)
    }
}

fn refused(reason: PackageRefusal) -> Result<Option<VerifiedPackage>, PackageCheckError> {
    Err(PackageCheckError::Refused(reason))
}

#[test]
fn a_store_package_in_windows_apps_is_verified_with_its_publisher() {
    let mut script = Script::calculator();
    let verified = script.run().unwrap().expect("a verified package");
    assert_eq!(
        verified.principal.to_string(),
        "win-package:Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"
    );
    assert_eq!(verified.publisher, script.registration.publisher);
    assert_eq!(verified.display_name, "Windows Calculator");
    assert_eq!(verified.publisher_display_name, "Microsoft Corporation");
    assert_eq!(verified.generation, 77);
    assert_eq!(
        script.asked,
        [
            "start_time",
            "handle_package",
            "start_time",
            "registration",
            "location",
            "files_writable",
            "start_time"
        ]
    );
}

#[test]
fn a_system_package_under_the_windows_folder_is_verified() {
    let mut script = Script::calculator();
    script.registration.signature_kind = SIGNATURE_KIND_SYSTEM;
    // C:\ = 1, Windows = 5, ImmersiveControlPanel = 6; the Windows folder is a root.
    script.location = Location {
        roots: vec![3, 5],
        roots_complete: true,
        install_chain: vec![1, 5, 6],
        image_chain: vec![1, 5, 6],
        mutable_directory: None,
    };
    assert!(script.run().unwrap().is_some());
}

#[test]
fn an_image_in_a_subfolder_of_the_install_directory_is_verified() {
    let mut script = Script::calculator();
    script.location.image_chain.push(8);
    assert!(script.run().unwrap().is_some());
}

#[test]
fn a_process_without_a_package_identity_is_left_to_the_classic_reader() {
    let mut script = Script::calculator();
    script.handle = None;
    assert_eq!(script.run(), Ok(None));
    assert_eq!(script.asked, ["start_time", "handle_package"]);
}

#[test]
fn a_replaced_process_around_the_handle_read_is_not_a_package() {
    let mut script = Script::calculator();
    script.starts = vec![77, 78];
    assert_eq!(script.run(), Err(PackageCheckError::ProcessChanged));
    assert!(!script.asked.contains(&"registration"));
}

#[test]
fn a_process_replaced_during_the_check_is_not_verified() {
    let mut script = Script::calculator();
    script.starts = vec![77, 77, 78];
    assert_eq!(script.run(), Err(PackageCheckError::ProcessChanged));
}

#[test]
fn a_registration_for_another_package_is_unreadable() {
    let mutations: [fn(&mut Script); 4] = [
        |script: &mut Script| script.registration.full_name = "Other_1.0.0.0_x64__abc".into(),
        |script: &mut Script| script.registration.family = "Other_abc".into(),
        |script: &mut Script| {
            script.handle.as_mut().unwrap().application_user_model_id = "NoApplication".into()
        },
        |script: &mut Script| {
            script.handle.as_mut().unwrap().application_user_model_id = "Family_abc!".into()
        },
    ];
    for mutate in mutations {
        let mut script = Script::calculator();
        mutate(&mut script);
        assert_eq!(script.run(), Err(PackageCheckError::Unreadable));
        assert!(!script.asked.contains(&"location"));
    }
}

#[test]
fn a_developer_or_enterprise_or_unsigned_package_is_not_store_signed() {
    for kind in [0, 1, 2, 5, -1] {
        let mut script = Script::calculator();
        script.registration.signature_kind = kind;
        assert_eq!(
            script.run(),
            refused(PackageRefusal::NotStoreSigned),
            "kind {kind}"
        );
        // Refused before anything about its files is read.
        assert!(!script.asked.contains(&"location"), "kind {kind}");
        assert!(!script.asked.contains(&"files_writable"), "kind {kind}");
    }
}

#[test]
fn a_development_mode_registration_is_not_store_signed_even_with_a_store_kind() {
    let mut script = Script::calculator();
    script.registration.development_mode = true;
    assert_eq!(script.run(), refused(PackageRefusal::NotStoreSigned));
    assert!(!script.asked.contains(&"location"));
}

#[test]
fn a_package_windows_reports_as_modified_has_a_bad_status() {
    let mut script = Script::calculator();
    script.registration.status_ok = false;
    assert_eq!(script.run(), refused(PackageRefusal::StatusBad));
    assert!(!script.asked.contains(&"location"));
}

#[test]
fn an_unsigned_package_with_a_bad_status_reports_its_signature_first() {
    // Checking the status before the signature turns this red.
    let mut script = Script::calculator();
    script.registration.signature_kind = 1;
    script.registration.status_ok = false;
    assert_eq!(script.run(), refused(PackageRefusal::NotStoreSigned));
}

#[test]
fn a_bad_status_package_with_an_external_location_reports_its_status_first() {
    // Checking the location before the status turns this red.
    let mut script = Script::calculator();
    script.registration.status_ok = false;
    script.registration.external_location = true;
    assert_eq!(script.run(), refused(PackageRefusal::StatusBad));
}

#[test]
fn a_sparse_or_external_location_package_is_refused_before_its_folders_are_read() {
    let mut script = Script::calculator();
    script.registration.external_location = true;
    assert_eq!(script.run(), refused(PackageRefusal::ExternalLocation));
    assert!(!script.asked.contains(&"location"));
    assert!(!script.asked.contains(&"files_writable"));
}

#[test]
fn an_install_directory_outside_every_package_root_is_an_external_location() {
    let mut script = Script::calculator();
    // C:\ = 1, Users = 10, person = 11, install = 12.
    script.location.install_chain = vec![1, 10, 11, 12];
    script.location.image_chain = vec![1, 10, 11, 12];
    assert_eq!(script.run(), refused(PackageRefusal::ExternalLocation));
    assert!(!script.asked.contains(&"files_writable"));
}

#[test]
fn a_package_root_must_be_an_ancestor_not_the_install_directory_itself() {
    let mut script = Script::calculator();
    script.location.roots = vec![4];
    assert_eq!(script.run(), refused(PackageRefusal::ExternalLocation));
}

#[test]
fn an_image_outside_the_install_directory_is_an_external_location() {
    for image_chain in [vec![1, 13], vec![1, 2, 3], vec![1, 2, 3, 14], vec![]] {
        let mut script = Script::calculator();
        script.location.image_chain = image_chain.clone();
        assert_eq!(
            script.run(),
            refused(PackageRefusal::ExternalLocation),
            "{image_chain:?}"
        );
        assert!(!script.asked.contains(&"files_writable"), "{image_chain:?}");
    }
}

#[test]
fn an_empty_install_chain_is_unreadable() {
    let mut script = Script::calculator();
    script.location.install_chain.clear();
    assert_eq!(script.run(), Err(PackageCheckError::Unreadable));
}

#[test]
fn an_image_inside_the_mutable_location_has_writable_files() {
    let mut script = Script::calculator();
    script.registration.mutable_location = true;
    script.location.image_chain.push(15);
    script.location.mutable_directory = Some(15);
    assert_eq!(script.run(), refused(PackageRefusal::FilesWritable));
    assert!(!script.asked.contains(&"files_writable"));
}

#[test]
fn a_mutable_location_outside_the_image_tree_does_not_refuse() {
    let mut script = Script::calculator();
    script.registration.mutable_location = true;
    script.location.mutable_directory = Some(16);
    assert!(script.run().unwrap().is_some());
}

#[test]
fn a_declared_mutable_location_that_was_not_read_is_unreadable() {
    let mut script = Script::calculator();
    script.registration.mutable_location = true;
    assert_eq!(script.run(), Err(PackageCheckError::Unreadable));
}

#[test]
fn session_writable_package_folders_are_refused() {
    let mut script = Script::calculator();
    script.writable = true;
    assert_eq!(script.run(), refused(PackageRefusal::FilesWritable));
}

#[test]
fn an_external_install_with_writable_folders_reports_its_location_first() {
    // Checking writability before the location turns this red.
    let mut script = Script::calculator();
    script.location.install_chain = vec![1, 10, 11, 12];
    script.location.image_chain = vec![1, 10, 11, 12];
    script.writable = true;
    assert_eq!(script.run(), refused(PackageRefusal::ExternalLocation));
}

#[test]
fn a_writable_package_without_a_publisher_reports_writable_files_first() {
    // Checking the publisher before writability turns this red.
    let mut script = Script::calculator();
    script.writable = true;
    script.registration.publisher = " ".into();
    assert_eq!(script.run(), refused(PackageRefusal::FilesWritable));
}

#[test]
fn a_package_without_a_publisher_is_unreadable() {
    let mut script = Script::calculator();
    script.registration.publisher.clear();
    assert_eq!(script.run(), Err(PackageCheckError::Unreadable));
}

#[test]
fn an_install_directory_under_no_root_that_was_read_is_unproven_when_a_root_was_not() {
    let mut script = Script::calculator();
    script.location.roots = vec![9];
    script.location.roots_complete = false;
    assert_eq!(script.run(), Err(PackageCheckError::Unreadable));
    // Under a root that was read, an unread root does not matter.
    script.location.roots = vec![3];
    assert!(script.run().unwrap().is_some());
}

#[test]
fn a_denied_file_read_is_its_own_refusal() {
    assert_eq!(
        file_read_error(Some(5)),
        PackageCheckError::Refused(PackageRefusal::FilesUnreadable)
    );
    for other in [None, Some(2), Some(32)] {
        assert_eq!(file_read_error(other), PackageCheckError::Unreadable);
    }
}

#[test]
fn a_package_whose_files_windows_will_not_let_us_read_is_refused_by_name() {
    struct Denied(Script);
    impl PackageReads for Denied {
        type Id = u32;
        fn start_time(&mut self) -> Result<u64, PackageCheckError> {
            self.0.start_time()
        }
        fn handle_package(&mut self) -> Result<Option<HandlePackage>, PackageCheckError> {
            self.0.handle_package()
        }
        fn registration(&mut self, name: &str) -> Result<Registration, PackageCheckError> {
            self.0.registration(name)
        }
        fn location(&mut self, _: &Registration) -> Result<Location<u32>, PackageCheckError> {
            self.0.asked.push("location");
            Err(file_read_error(Some(5)))
        }
        fn files_writable(&mut self, index: usize) -> Result<bool, PackageCheckError> {
            self.0.files_writable(index)
        }
    }
    let mut denied = Denied(Script::calculator());
    assert_eq!(
        verify_package(&mut denied),
        refused(PackageRefusal::FilesUnreadable)
    );
    assert!(!denied.0.asked.contains(&"files_writable"));
    // An unsigned package is still named for its signature first.
    let mut denied = Denied(Script::calculator());
    denied.0.registration.signature_kind = 1;
    assert_eq!(
        verify_package(&mut denied),
        refused(PackageRefusal::NotStoreSigned)
    );
    assert!(!denied.0.asked.contains(&"location"));
}

#[test]
fn reasons_are_the_approved_words() {
    assert_eq!(
        [
            PackageRefusal::NotStoreSigned,
            PackageRefusal::ExternalLocation,
            PackageRefusal::FilesWritable,
            PackageRefusal::StatusBad,
            PackageRefusal::FilesUnreadable,
        ]
        .map(PackageRefusal::reason),
        [
            "package_not_store_signed",
            "package_external_location",
            "package_files_writable",
            "package_status_bad",
            "package_files_unreadable",
        ]
    );
}

#[test]
fn a_claimed_principal_needs_a_whole_application_user_model_id() {
    let mut handle = Script::calculator().handle.unwrap();
    assert_eq!(
        claimed_principal(&handle).unwrap().to_string(),
        "win-package:Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"
    );
    handle.application_user_model_id = "!App".into();
    assert_eq!(claimed_principal(&handle), None);
}

fn child(number: u32, pid: u32, class: &str) -> ChildWindow {
    ChildWindow {
        number,
        pid,
        tid: number + 1,
        class: class.into(),
    }
}

#[test]
fn a_frame_hosts_its_single_core_window_child() {
    let children = [
        child(1, 10, "ApplicationFrameTitleBarWindow"),
        child(2, 20, CORE_WINDOW_CLASS),
        child(3, 10, "ApplicationFrameInputSinkWindow"),
    ];
    assert_eq!(frame_content(10, &children), Some(&children[1]));
}

#[test]
fn a_frame_without_exactly_one_foreign_core_window_has_no_content_owner() {
    let title = child(1, 10, "ApplicationFrameTitleBarWindow");
    for children in [
        vec![],
        vec![title.clone()],
        vec![
            child(2, 20, CORE_WINDOW_CLASS),
            child(3, 30, CORE_WINDOW_CLASS),
        ],
        vec![
            child(2, 20, CORE_WINDOW_CLASS),
            child(3, 20, CORE_WINDOW_CLASS),
        ],
        vec![title.clone(), child(2, 10, CORE_WINDOW_CLASS)],
        vec![child(2, 0, CORE_WINDOW_CLASS)],
    ] {
        assert_eq!(frame_content(10, &children), None, "{children:?}");
    }
}
