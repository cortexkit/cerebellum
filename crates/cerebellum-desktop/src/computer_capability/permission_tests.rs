mod accessibility_pane {
    use crate::computer_capability::permissions::{
        accessibility_pane_name, accessibility_regrant_remedy,
    };

    #[test]
    fn a_missing_permission_names_the_program_and_its_pane() {
        assert_eq!(
            crate::computer_capability::permissions::turn_on_in_settings(
                "Browser and Computer Use",
                accessibility_pane_name(Some((27, 0)))
            ),
            "Turn on Browser and Computer Use in System Settings > Privacy & Security > Device Control and Data Access, then try again."
        );
    }

    #[test]
    fn from_macos_27_3_on_the_person_is_told_which_of_the_two_buttons_is_right() {
        use crate::computer_capability::permissions::{allow_every_app, has_single_app_choice};
        assert_eq!(
            allow_every_app(
                "Browser and Computer Use",
                accessibility_pane_name(Some((27, 3)))
            ),
            "In System Settings > Privacy & Security > System & App Protection Override, press +, \
             choose Browser and Computer Use, and then \"Override System Protections\" (\"Choose \
             Apps\" isn't enough). Then try again."
        );
        assert!(!has_single_app_choice(Some((26, 4))));
        assert!(!has_single_app_choice(Some((27, 2))));
        assert!(has_single_app_choice(Some((27, 3))));
        assert!(has_single_app_choice(Some((28, 0))));
        assert!(!has_single_app_choice(None));
    }

    #[test]
    fn the_accessibility_pane_has_the_name_of_the_running_macos() {
        for (macos, name) in [
            ((15, 7), "Accessibility"),
            ((26, 4), "Accessibility"),
            ((27, 0), "Device Control and Data Access"),
            ((27, 2), "Device Control and Data Access"),
            ((27, 3), "System & App Protection Override"),
            ((27, 10), "System & App Protection Override"),
            ((28, 0), "System & App Protection Override"),
        ] {
            assert_eq!(accessibility_pane_name(Some(macos)), name, "{macos:?}");
        }
    }

    #[test]
    fn an_unread_version_names_every_pane() {
        assert_eq!(
            accessibility_pane_name(None),
            "System & App Protection Override (Device Control and Data Access before macOS 27.3, \
             Accessibility before macOS 27)"
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn other_platforms_keep_the_accessibility_wording() {
        assert_eq!(
            crate::computer_capability::permissions::running_accessibility_pane_name(),
            "Accessibility"
        );
    }

    #[test]
    fn the_macos_regrant_remedy_names_the_running_pane() {
        assert_eq!(
            accessibility_regrant_remedy("macos", Some((26, 0))),
            "On macOS, this module may not read other applications' accessibility trees; the \
             Accessibility permission must be granted to it again"
        );
        assert_eq!(
            accessibility_regrant_remedy("macos", Some((27, 1))),
            "On macOS, this module may not read other applications' accessibility trees; the \
             Device Control and Data Access permission must be granted to it again"
        );
    }

    #[test]
    fn the_macos_regrant_remedy_without_a_version_names_every_pane() {
        assert_eq!(
            accessibility_regrant_remedy("macos", None),
            "On macOS, this module may not read other applications' accessibility trees; grant \
             it access again in System & App Protection Override (Device Control and Data \
             Access before macOS 27.3, Accessibility before macOS 27)"
        );
    }

    #[test]
    fn the_windows_regrant_remedy_is_the_windows_permission_remedy() {
        assert_eq!(
            accessibility_regrant_remedy("windows", None),
            "On Windows, run Browser and Computer Use and the app without administrator rights in \
             the same desktop session, then restart Browser and Computer Use with \
             `ck module restart cerebellum`. If the app still can't be used, tell the person"
        );
    }

    #[test]
    fn the_linux_regrant_remedy_names_no_other_platform() {
        let remedy = accessibility_regrant_remedy("linux", None);
        assert_eq!(
            remedy,
            "this module may not read other applications' accessibility trees; restore that \
             access in the desktop session, then read again"
        );
        assert!(!remedy.contains("macOS") && !remedy.contains("Windows"));
    }
}
