use super::*;

/// Scripted readings that record which ones the check asked for.
struct Script {
    starts: Vec<u64>,
    handle: Option<HandlePackage>,
    /// What the handle reports when it is read again, if not the same.
    handle_later: Option<Option<HandlePackage>>,
    registration: Registration,
    /// The name recorded when the process started.
    start: String,
    /// The final name of the file that opening `start` finds.
    program: String,
    /// The final name of the registered install folder.
    folder: String,
    fixed_volume: bool,
    /// What opening `start` finds when it is opened again, if not the same.
    program_later: Option<String>,
    logon: Result<(), PackageCheckError>,
    asked: Vec<&'static str>,
}

const CALCULATOR_FULL_NAME: &str = "Microsoft.WindowsCalculator_11.2502.2.0_arm64__8wekyb3d8bbwe";
const CALCULATOR_FAMILY: &str = "Microsoft.WindowsCalculator_8wekyb3d8bbwe";
const CALCULATOR_FOLDER: &str =
    r"C:\Program Files\WindowsApps\Microsoft.WindowsCalculator_11.2502.2.0_arm64__8wekyb3d8bbwe";
/// The kernel's name of [`CALCULATOR_FOLDER`].
const CALCULATOR_NATIVE: &str = r"\Device\HarddiskVolume3\Program Files\WindowsApps\Microsoft.WindowsCalculator_11.2502.2.0_arm64__8wekyb3d8bbwe";
const MICROSOFT: &str =
    "CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US";

impl Script {
    /// Calculator as the Store installs it under `C:\Program Files\WindowsApps`.
    fn calculator() -> Self {
        Self {
            starts: vec![77],
            handle: Some(HandlePackage {
                full_name: CALCULATOR_FULL_NAME.into(),
                application_user_model_id: format!("{CALCULATOR_FAMILY}!App"),
            }),
            handle_later: None,
            registration: Registration {
                full_name: CALCULATOR_FULL_NAME.into(),
                family: CALCULATOR_FAMILY.into(),
                publisher: MICROSOFT.into(),
                display_name: "Windows Calculator".into(),
                signature_kind: SIGNATURE_KIND_STORE,
                development_mode: false,
                status_ok: true,
                external_location: false,
                mutable_location: false,
                installed_path: CALCULATOR_FOLDER.into(),
            },
            start: format!(r"{CALCULATOR_NATIVE}\CalculatorApp.exe"),
            program: format!(r"{CALCULATOR_NATIVE}\CalculatorApp.exe"),
            folder: CALCULATOR_NATIVE.into(),
            fixed_volume: true,
            program_later: None,
            logon: Ok(()),
            asked: Vec::new(),
        }
    }

    /// Settings, a System package under `C:\Windows\ImmersiveControlPanel`.
    fn settings() -> Self {
        let full_name = "windows.immersivecontrolpanel_10.0.8.1000_neutral_neutral_cw5n1h2txyewy";
        let family = "windows.immersivecontrolpanel_cw5n1h2txyewy";
        let mut script = Self::calculator();
        script.handle = Some(HandlePackage {
            full_name: full_name.into(),
            application_user_model_id: format!("{family}!microsoft.windows.immersivecontrolpanel"),
        });
        script.registration.full_name = full_name.into();
        script.registration.family = family.into();
        script.registration.publisher =
            "CN=Microsoft Windows, O=Microsoft Corporation, L=Redmond, S=Washington, C=US".into();
        script.registration.display_name = "Settings".into();
        script.registration.signature_kind = SIGNATURE_KIND_SYSTEM;
        script.registration.installed_path = r"C:\Windows\ImmersiveControlPanel".into();
        script.folder = r"\Device\HarddiskVolume3\Windows\ImmersiveControlPanel".into();
        script.runs(r"\Device\HarddiskVolume3\Windows\ImmersiveControlPanel\SystemSettings.exe");
        script
    }

    /// Run the program at `native`, whose name still finds the same file.
    fn runs(&mut self, native: &str) {
        self.start = native.into();
        self.program = native.into();
    }

    fn run(&mut self) -> Result<Option<VerifiedPackage>, PackageCheckError> {
        verify_package(self)
    }
}

impl PackageReads for Script {
    fn start_time(&mut self) -> Result<u64, PackageCheckError> {
        self.asked.push("start_time");
        let start = self.starts[0];
        if self.starts.len() > 1 {
            self.starts.remove(0);
        }
        Ok(start)
    }

    fn handle_package(&mut self) -> Result<Option<HandlePackage>, PackageCheckError> {
        let again = self.asked.contains(&"handle_package");
        self.asked.push("handle_package");
        Ok(match (&self.handle_later, again) {
            (Some(later), true) => later.clone(),
            _ => self.handle.clone(),
        })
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

    fn start_name(&mut self) -> Result<String, PackageCheckError> {
        self.asked.push("start_name");
        Ok(self.start.clone())
    }

    fn compare_program(
        &mut self,
        folder: &str,
        start: &str,
        compare: fn(&ProgramNames) -> Option<String>,
    ) -> Result<Option<String>, PackageCheckError> {
        assert_eq!(
            Some(folder),
            plain_drive_folder(&self.registration.installed_path)
        );
        assert_eq!(start, self.start);
        let again = self.asked.contains(&"compare_program");
        self.asked.push("compare_program");
        Ok(compare(&ProgramNames {
            start: start.into(),
            program: match (&self.program_later, again) {
                (Some(later), true) => later.clone(),
                _ => self.program.clone(),
            },
            folder: self.folder.clone(),
            fixed_volume: self.fixed_volume,
        }))
    }

    fn console_logon(&mut self) -> Result<(), PackageCheckError> {
        self.asked.push("console_logon");
        self.logon
    }
}

fn refused(reason: PackageRefusal) -> Result<Option<VerifiedPackage>, PackageCheckError> {
    Err(PackageCheckError::Refused(reason))
}

/// Every reading a verified package takes, in order. None reads its files.
const VERIFIED_READS: [&str; 11] = [
    "start_time",
    "handle_package",
    "start_time",
    "registration",
    "start_name",
    "compare_program",
    "console_logon",
    "start_name",
    "compare_program",
    "handle_package",
    "start_time",
];

#[test]
fn a_store_package_in_windows_apps_is_verified_from_its_registration_alone() {
    let mut script = Script::calculator();
    let verified = script.run().unwrap().expect("a verified package");
    assert_eq!(
        verified.principal.to_string(),
        "win-package:Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"
    );
    assert_eq!(verified.publisher, MICROSOFT);
    assert_eq!(verified.display_name, "Windows Calculator");
    assert_eq!(verified.signature_kind, SIGNATURE_KIND_STORE);
    assert_eq!(verified.generation, 77);
    assert_eq!(
        verified.image_path,
        format!(r"{CALCULATOR_FOLDER}\CalculatorApp.exe")
    );
    assert_eq!(script.asked, VERIFIED_READS);
}

#[test]
fn a_system_package_such_as_settings_is_verified() {
    let mut script = Script::settings();
    let verified = script.run().unwrap().expect("a verified package");
    assert_eq!(
        verified.principal.to_string(),
        "win-package:windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel"
    );
    assert_eq!(verified.signature_kind, SIGNATURE_KIND_SYSTEM);
    assert_eq!(script.asked, VERIFIED_READS);
}

#[test]
fn a_package_without_a_display_name_is_called_by_its_package_name() {
    for empty in ["", " \n"] {
        let mut script = Script::calculator();
        script.registration.display_name = empty.into();
        let verified = script.run().unwrap().expect("a verified package");
        assert_eq!(verified.display_name, "Microsoft.WindowsCalculator");
    }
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
fn a_process_whose_package_changed_before_the_action_is_not_verified() {
    let other = HandlePackage {
        full_name: "Contoso.Calculator_1.0.0.0_x64__abcdefghjkmnp".into(),
        application_user_model_id: "Contoso.Calculator_abcdefghjkmnp!App".into(),
    };
    let mut newer = Script::calculator().handle.unwrap();
    newer.full_name = "Microsoft.WindowsCalculator_11.2503.0.0_arm64__8wekyb3d8bbwe".into();
    let mut other_application = Script::calculator().handle.unwrap();
    other_application.application_user_model_id = format!("{CALCULATOR_FAMILY}!Other");
    for later in [None, Some(other), Some(newer), Some(other_application)] {
        let mut script = Script::calculator();
        script.handle_later = Some(later.clone());
        assert_eq!(
            script.run(),
            Err(PackageCheckError::ProcessChanged),
            "{later:?}"
        );
    }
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
        assert!(!script.asked.contains(&"console_logon"));
    }
}

#[test]
fn an_application_id_outside_the_full_names_own_family_is_unreadable() {
    // Another publisher id, another name, or a full name without its five
    // parts: the handle's two readings disagree about the package.
    for (full_name, family) in [
        (
            "Microsoft.WindowsCalculator_11.2502.2.0_arm64__abcdefghjkmnp",
            CALCULATOR_FAMILY,
        ),
        (
            CALCULATOR_FULL_NAME,
            "Microsoft.WindowsCalculator_abcdefghjkmnp",
        ),
        (
            CALCULATOR_FULL_NAME,
            "Microsoft.WindowsCalcu1ator_8wekyb3d8bbwe",
        ),
        (
            "Microsoft.WindowsCalculator_8wekyb3d8bbwe",
            CALCULATOR_FAMILY,
        ),
        ("_11.2502.2.0_arm64__8wekyb3d8bbwe", "_8wekyb3d8bbwe"),
    ] {
        let mut script = Script::calculator();
        script.handle = Some(HandlePackage {
            full_name: full_name.into(),
            application_user_model_id: format!("{family}!App"),
        });
        script.registration.full_name = full_name.into();
        script.registration.family = family.into();
        assert_eq!(
            script.run(),
            Err(PackageCheckError::Unreadable),
            "{full_name} {family}"
        );
        assert!(!script.asked.contains(&"registration"), "{full_name}");
    }
}

#[test]
fn a_full_name_names_its_family_with_the_publisher_id() {
    assert_eq!(
        full_name_family(CALCULATOR_FULL_NAME).as_deref(),
        Some(CALCULATOR_FAMILY)
    );
    assert_eq!(
        full_name_family("windows.immersivecontrolpanel_10.0.8.1000_neutral_neutral_cw5n1h2txyewy")
            .as_deref(),
        Some("windows.immersivecontrolpanel_cw5n1h2txyewy")
    );
    for malformed in [
        "",
        "Name_1.0.0.0_x64_",
        "Name_1.0.0.0_x64__id_extra",
        "Name",
    ] {
        assert_eq!(full_name_family(malformed), None, "{malformed}");
    }
}

#[test]
fn a_developer_or_enterprise_or_unsigned_package_is_not_store_signed() {
    // 0 none, 1 developer, 2 enterprise; 5 and -1 are no kind Windows names.
    for kind in [0, 1, 2, 5, -1] {
        let mut script = Script::calculator();
        script.registration.signature_kind = kind;
        assert_eq!(
            script.run(),
            refused(PackageRefusal::NotStoreSigned),
            "kind {kind}"
        );
        assert!(!script.asked.contains(&"console_logon"), "kind {kind}");
    }
}

#[test]
fn a_development_mode_registration_is_not_store_signed_even_with_a_store_kind() {
    let mut script = Script::calculator();
    script.registration.development_mode = true;
    assert_eq!(script.run(), refused(PackageRefusal::NotStoreSigned));
}

#[test]
fn a_package_windows_reports_as_modified_has_a_bad_status() {
    let mut script = Script::calculator();
    script.registration.status_ok = false;
    assert_eq!(script.run(), refused(PackageRefusal::StatusBad));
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
fn a_sparse_or_external_location_package_is_refused() {
    let mut script = Script::calculator();
    script.registration.external_location = true;
    assert_eq!(script.run(), refused(PackageRefusal::ExternalLocation));
    assert!(!script.asked.contains(&"console_logon"));
}

#[test]
fn a_package_with_a_mutable_folder_has_writable_files() {
    let mut script = Script::calculator();
    script.registration.mutable_location = true;
    assert_eq!(script.run(), refused(PackageRefusal::FilesWritable));
    assert!(!script.asked.contains(&"console_logon"));
}

fn image_outside() -> Result<Option<VerifiedPackage>, PackageCheckError> {
    refused(PackageRefusal::ImageOutsidePackage)
}

#[test]
fn a_package_on_a_removable_volume_is_refused_like_a_program_there() {
    let mut script = Script::calculator();
    script.fixed_volume = false;
    assert_eq!(script.run(), image_outside());
    assert!(!script.asked.contains(&"console_logon"));
    // The proof right before an action finds it as well.
    assert_eq!(
        reprove_package(&mut script),
        Err(PackageCheckError::Refused(
            PackageRefusal::ImageOutsidePackage
        ))
    );
}

#[test]
fn a_program_started_under_the_package_identity_from_outside_its_folder_is_refused() {
    // `Invoke-CommandInDesktopPackage` gives any program the package's
    // identity; the registration and the handle then look like the real app.
    for start in [
        r"\Device\HarddiskVolume3\Users\me\AppData\Local\Temp\lookalike.exe",
        &format!(r"{CALCULATOR_NATIVE}Evil\CalculatorApp.exe"),
        &format!(r"{CALCULATOR_NATIVE}\CalculatorApp.exe").replace("Volume3", "Volume4"),
        // A folder that another drive letter or a share calls `C:\...`.
        &format!(
            r"\Device\HarddiskVolume3\Users\me\fake-c{}\CalculatorApp.exe",
            &CALCULATOR_FOLDER[2..]
        ),
        // The folder itself is not a program inside it.
        CALCULATOR_NATIVE,
    ] {
        let mut script = Script::calculator();
        script.runs(start);
        assert_eq!(script.run(), image_outside(), "{start}");
        assert!(!script.asked.contains(&"console_logon"), "{start}");
    }
}

#[test]
fn a_program_that_is_not_on_a_local_volume_is_refused_without_opening_it() {
    for start in [
        r"\Device\Mup\server\share\CalculatorApp.exe",
        r"\\server\share\CalculatorApp.exe",
        &format!(r"{CALCULATOR_FOLDER}\CalculatorApp.exe"),
    ] {
        let mut script = Script::calculator();
        script.runs(start);
        assert_eq!(script.run(), image_outside(), "{start}");
        assert!(!script.asked.contains(&"compare_program"), "{start}");
    }
}

#[test]
fn a_link_to_the_real_program_at_the_lookalikes_place_is_refused() {
    // The lookalike ran from the person's folder, which was then replaced by a
    // link to the real one. Opening its start name now finds the real program.
    let mut script = Script::calculator();
    script.start = r"\Device\HarddiskVolume3\Users\me\link\CalculatorApp.exe".into();
    assert_eq!(script.run(), image_outside());
}

#[test]
fn another_spelling_of_the_installed_program_is_refused() {
    for start in [
        r"\Device\HarddiskVolume3\PROGRA~1\WINDOW~1\MICROS~1.WIN\CalculatorApp.exe".to_owned(),
        Script::calculator().start.to_lowercase(),
    ] {
        let mut script = Script::calculator();
        script.start = start.clone();
        assert_eq!(script.run(), image_outside(), "{start}");
    }
}

#[test]
fn an_install_folder_that_is_not_a_plain_drive_path_is_unreadable() {
    for installed in [
        "",
        r"C:\",
        r"\\server\share\App",
        r"\\?\C:\App",
        r"\Device\HarddiskVolume3\App",
        "relative",
    ] {
        let mut script = Script::calculator();
        script.registration.installed_path = installed.into();
        assert_eq!(
            script.run(),
            Err(PackageCheckError::Unreadable),
            "{installed}"
        );
        assert!(!script.asked.contains(&"compare_program"), "{installed}");
    }
}

#[test]
fn a_program_that_moved_during_the_check_is_not_verified() {
    let mut script = Script::calculator();
    script.program_later = Some(format!(r"{CALCULATOR_NATIVE}\Moved.exe"));
    assert_eq!(script.run(), Err(PackageCheckError::ProcessChanged));
}

#[test]
fn the_install_folder_is_checked_after_the_registration_refusals() {
    // A program outside the folder in a package that is refused anyway gets
    // the registration's own refusal, and its program is never opened.
    let mut script = Script::calculator();
    script.registration.external_location = true;
    script.runs(r"\Device\HarddiskVolume3\Users\me\lookalike.exe");
    assert_eq!(script.run(), refused(PackageRefusal::ExternalLocation));
    assert!(!script.asked.contains(&"start_name"));
}

#[test]
fn the_check_before_an_action_makes_the_whole_proof_again() {
    let mut script = Script::calculator();
    assert_eq!(reprove_package(&mut script), Ok(()));
    // Everything a verified package reads, except the console logon.
    assert_eq!(
        script.asked,
        VERIFIED_READS
            .into_iter()
            .filter(|read| *read != "console_logon")
            .collect::<Vec<_>>()
    );

    type Mutation = (fn(&mut Script), PackageCheckError);
    let mutations: [Mutation; 4] = [
        (
            |script| script.runs(r"\Device\HarddiskVolume3\Users\me\lookalike.exe"),
            PackageCheckError::Refused(PackageRefusal::ImageOutsidePackage),
        ),
        (
            |script| script.registration.development_mode = true,
            PackageCheckError::Refused(PackageRefusal::NotStoreSigned),
        ),
        (
            |script| script.registration.status_ok = false,
            PackageCheckError::Refused(PackageRefusal::StatusBad),
        ),
        (
            |script| script.starts = vec![77, 77, 78],
            PackageCheckError::ProcessChanged,
        ),
    ];
    for (mutate, expected) in mutations {
        let mut script = Script::calculator();
        mutate(&mut script);
        assert_eq!(reprove_package(&mut script), Err(expected));
    }

    // A classic program has no package to prove.
    let mut script = Script::calculator();
    script.handle = None;
    assert_eq!(reprove_package(&mut script), Ok(()));
}

#[test]
fn a_package_without_a_publisher_is_unreadable() {
    let mut script = Script::calculator();
    script.registration.publisher = " ".into();
    assert_eq!(script.run(), Err(PackageCheckError::Unreadable));
    assert!(!script.asked.contains(&"console_logon"));
}

#[test]
fn a_failed_console_logon_check_ends_the_package_check() {
    for failure in [
        PackageCheckError::Unreadable,
        PackageCheckError::ProcessChanged,
        PackageCheckError::Deadline,
    ] {
        let mut script = Script::calculator();
        script.logon = Err(failure);
        assert_eq!(script.run(), Err(failure));
        assert_eq!(
            script.asked,
            [
                "start_time",
                "handle_package",
                "start_time",
                "registration",
                "start_name",
                "compare_program",
                "console_logon"
            ]
        );
    }
}

#[test]
fn reasons_are_the_approved_words() {
    assert_eq!(
        [
            PackageRefusal::NotStoreSigned,
            PackageRefusal::ExternalLocation,
            PackageRefusal::FilesWritable,
            PackageRefusal::StatusBad,
            PackageRefusal::ImageOutsidePackage,
        ]
        .map(PackageRefusal::reason),
        [
            "package_not_store_signed",
            "package_external_location",
            "package_files_writable",
            "package_status_bad",
            "package_external_location",
        ]
    );
    // A program outside the install folder is told apart only internally:
    // the agent reads the same words as for a declared external location.
    assert_eq!(
        PackageRefusal::ImageOutsidePackage.remedy(),
        PackageRefusal::ExternalLocation.remedy()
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
