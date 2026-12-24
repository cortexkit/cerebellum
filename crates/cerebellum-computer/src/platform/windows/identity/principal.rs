//! The Windows grant principal is distinct from any particular live process.

use std::fmt::{self, Write};
use std::str::FromStr;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Principal {
    Signed {
        root: [u8; 32],
        cn: String,
        organization: String,
        program: String,
    },
    Packaged {
        family: String,
        application: String,
    },
    Unsigned {
        sha256: [u8; 32],
        image_name: String,
    },
}

impl Principal {
    /// The name in the checked certificate that signed the program, with its
    /// organization when that differs. `None` for other programs.
    pub fn signer_name(&self) -> Option<String> {
        let Self::Signed {
            cn, organization, ..
        } = self
        else {
            return None;
        };
        let name = match (cn.as_str(), organization.as_str()) {
            (cn, "") => cn.to_owned(),
            ("", organization) => organization.to_owned(),
            (cn, organization) if cn == organization => cn.to_owned(),
            (cn, organization) => format!("{cn}, {organization}"),
        };
        (!name.is_empty()).then_some(name)
    }

    pub fn executable(&self) -> Option<&str> {
        match self {
            Self::Signed { program, .. } => Some(program),
            Self::Unsigned { image_name, .. } => Some(image_name),
            Self::Packaged { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidPrincipal;

impl fmt::Display for InvalidPrincipal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not a canonical Windows principal")
    }
}

impl std::error::Error for InvalidPrincipal {}

fn field(f: &mut fmt::Formatter<'_>, value: &str) -> fmt::Result {
    for ch in value.chars() {
        if matches!(ch, '%' | '/' | '\\' | ':' | ';' | '!') || ch.is_control() {
            for byte in ch.encode_utf8(&mut [0; 4]).as_bytes() {
                write!(f, "%{byte:02X}")?;
            }
        } else {
            f.write_char(ch)?;
        }
    }
    Ok(())
}

fn hex(f: &mut fmt::Formatter<'_>, digest: &[u8; 32]) -> fmt::Result {
    for byte in digest {
        write!(f, "{byte:02x}")?;
    }
    Ok(())
}

impl fmt::Display for Principal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Signed {
                root,
                cn,
                organization,
                program,
            } => {
                f.write_str("win-signed:")?;
                hex(f, root)?;
                f.write_str(":CN=")?;
                field(f, cn)?;
                f.write_str(";O=")?;
                field(f, organization)?;
                f.write_char('/')?;
                field(f, program)
            }
            Self::Packaged {
                family,
                application,
            } => {
                f.write_str("win-package:")?;
                field(f, family)?;
                f.write_char('!')?;
                field(f, application)
            }
            Self::Unsigned { sha256, image_name } => {
                f.write_str("win-unsigned:")?;
                hex(f, sha256)?;
                f.write_char('/')?;
                field(f, image_name)
            }
        }
    }
}

fn nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn byte(pair: &[u8]) -> Option<u8> {
    let [hi, lo] = pair else { return None };
    Some(nibble(*hi)? * 16 + nibble(*lo)?)
}

fn digest(encoded: &str) -> Option<[u8; 32]> {
    let mut digest = [0; 32];
    if encoded.len() != 2 * digest.len() {
        return None;
    }
    for (dst, pair) in digest.iter_mut().zip(encoded.as_bytes().as_chunks::<2>().0) {
        *dst = byte(pair)?;
    }
    Some(digest)
}

fn unescape(encoded: &str) -> Option<String> {
    let mut input = encoded.as_bytes().iter();
    let mut output = Vec::new();
    while let Some(&ch) = input.next() {
        output.push(if ch == b'%' {
            byte(&[*input.next()?, *input.next()?])?
        } else {
            ch
        });
    }
    String::from_utf8(output).ok()
}

impl FromStr for Principal {
    type Err = InvalidPrincipal;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        fn parse(value: &str) -> Option<Principal> {
            let (tier, body) = value.split_once(':')?;
            Some(match tier {
                "win-signed" => {
                    let (root, rest) = body.split_once(":CN=")?;
                    let (subject, program) = rest.split_once('/')?;
                    let (cn, organization) = subject.split_once(";O=")?;
                    if (cn.is_empty() && organization.is_empty()) || program.is_empty() {
                        return None;
                    }
                    Principal::Signed {
                        root: digest(root)?,
                        cn: unescape(cn)?,
                        organization: unescape(organization)?,
                        program: unescape(program)?,
                    }
                }
                "win-package" => {
                    let (family, application) = body.split_once('!')?;
                    if family.is_empty() || application.is_empty() {
                        return None;
                    }
                    Principal::Packaged {
                        family: unescape(family)?,
                        application: unescape(application)?,
                    }
                }
                "win-unsigned" => {
                    let (sha256, image_name) = body.split_once('/')?;
                    if image_name.is_empty() {
                        return None;
                    }
                    Principal::Unsigned {
                        sha256: digest(sha256)?,
                        image_name: unescape(image_name)?,
                    }
                }
                _ => return None,
            })
        }

        let principal = parse(value).ok_or(InvalidPrincipal)?;
        (principal.to_string() == value)
            .then_some(principal)
            .ok_or(InvalidPrincipal)
    }
}

/// These image names are never principals even when the signature is valid.
///
/// Sign-in, lock and protection surfaces must not be driven by an agent, even
/// with the person's approval: the shell hosts below by image name, because
/// `SearchHost.exe` and `TextInputHost.exe` share a package family with other
/// components, and the packaged surfaces in [`PROTECTED_PACKAGES`] by package.
/// `CredentialUIBroker.exe` draws the "Windows Security" prompt for a password
/// or PIN, where a button press can confirm a sign-in.
pub fn shell_image(name: &str) -> bool {
    [
        "explorer.exe",
        "ApplicationFrameHost.exe",
        "StartMenuExperienceHost.exe",
        "ShellExperienceHost.exe",
        "SearchHost.exe",
        "TextInputHost.exe",
        "CredentialUIBroker.exe",
    ]
    .iter()
    .any(|shell| name.eq_ignore_ascii_case(shell))
}

/// The packaged lock screen, sign-in and account prompts, Windows Hello
/// enrollment, SmartScreen's app-reputation prompt, family safety controls,
/// the assigned-access lock screen, Take a Test, Windows Security, and Phone
/// Link, by the package name that starts their family name. Phone Link shows
/// the person's phone, where they answer an agent's questions, so an agent in
/// it could give itself an approval. Windows Security is
/// `Microsoft.Windows.SecHealthUI` on Windows 10 and `Microsoft.SecHealthUI`
/// on Windows 11; both stay listed. A name that isn't installed refuses
/// nothing.
const PROTECTED_PACKAGES: &[&str] = &[
    "Microsoft.LockApp",
    "Microsoft.AAD.BrokerPlugin",
    "Microsoft.Windows.CloudExperienceHost",
    "Microsoft.CredDialogHost",
    "Microsoft.AccountsControl",
    "Microsoft.Windows.SecHealthUI",
    "Microsoft.SecHealthUI",
    "Microsoft.BioEnrollment",
    "Microsoft.Windows.Apprep.ChxApp",
    "Microsoft.Windows.ParentalControls",
    "Microsoft.Windows.AssignedAccessLockApp",
    "Microsoft.Windows.SecureAssessmentBrowser",
    "Microsoft.YourPhone",
];

/// Whether a package family (`<name>_<publisher id>`) is one of
/// [`PROTECTED_PACKAGES`]. The publisher id is ignored, so a same-named
/// package from any publisher is refused too.
pub fn protected_package(family: &str) -> bool {
    let name = family.rsplit_once('_').map_or(family, |(name, _)| name);
    PROTECTED_PACKAGES
        .iter()
        .any(|protected| name.eq_ignore_ascii_case(protected))
}

/// Whether a Windows principal names a shell, sign-in, lock or protection
/// surface: a program with a [`shell_image`] name or a [`protected_package`].
pub fn protected_surface(principal: &Principal) -> bool {
    match principal {
        Principal::Packaged { family, .. } => protected_package(family),
        other => other.executable().is_some_and(shell_image),
    }
}

/// Windows' own command and script hosts. Agents have their own shell tools, so
/// no agent may start or use one of these.
pub const SYSTEM_SCRIPT_HOSTS: &[&str] = &[
    "cmd.exe",
    "powershell.exe",
    "powershell_ise.exe",
    "wscript.exe",
    "cscript.exe",
    "mshta.exe",
    "rundll32.exe",
    "msiexec.exe",
];

/// Whether `principal` is a script host by the original file name in a program
/// that Microsoft signed. Windows keeps a second name for its own programs
/// below `C:\Windows\WinSxS`, and anyone can copy one under another name. A
/// program of another publisher that is called `cmd.exe` is an ordinary one.
///
/// `pwsh.dll` is the original file name of PowerShell 7's `pwsh.exe`.
pub fn signed_script_host(principal: &Principal) -> bool {
    let Principal::Signed {
        organization,
        program,
        ..
    } = principal
    else {
        return false;
    };
    organization.eq_ignore_ascii_case("Microsoft Corporation") && names_script_host(program)
}

/// Whether an unsigned program states the original file name of a script host.
/// A copy of `cmd.exe` with one changed byte has lost Microsoft's signature but
/// still states that name. The name of the file alone says nothing: another
/// publisher's unsigned `cmd.exe` is an ordinary program.
pub fn unsigned_script_host(principal: &Principal, original: Option<&str>) -> bool {
    matches!(principal, Principal::Unsigned { .. }) && original.is_some_and(names_script_host)
}

fn names_script_host(original: &str) -> bool {
    SYSTEM_SCRIPT_HOSTS
        .iter()
        .chain(&["pwsh.exe", "pwsh.dll"])
        .any(|host| original.eq_ignore_ascii_case(host))
}

/// Programs that run other programs' code, by the original file name that a
/// program states, or the file name of an unsigned one. Signer, name and bytes
/// are the same whichever app runs in such a program, so they can't say which
/// app the person approved.
const SHARED_RUNTIMES: &[&str] = &[
    "java.exe",
    "javaw.exe",
    "python.exe",
    "pythonw.exe",
    "py.exe",
    "pyw.exe",
    "node.exe",
    "dotnet.exe",
    // What Microsoft's `dotnet.exe` states as its original file name.
    ".NET Host",
    "deno.exe",
    "bun.exe",
    "electron.exe",
    "ruby.exe",
    "rubyw.exe",
    "wperl.exe",
    "msedgewebview2.exe",
    // The 64-bit edition states the first name, too.
    "AutoIt3.exe",
    "AutoIt3_x64.exe",
    "php-win.exe",
    // Shows the windows of every app in the Windows Subsystem for Linux.
    "msrdc.exe",
];

/// Whether `text` starts with `prefix`, without regard to ASCII case.
fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}

/// Whether `principal` is a runtime that many apps share: one of
/// [`SHARED_RUNTIMES`], any edition of AutoHotkey, of Perl, of Tk's `wish.exe` or of
/// PyPy, or Python from the Microsoft Store. An approval of one app would cover every
/// other app that runs in it, so an approval counts only for the running process
/// and ends with it.
///
/// `original` is the original file name that the program states, if it's known.
/// An unsigned program can state any name, so its own only adds to what its
/// file name says.
pub fn shared_runtime(principal: &Principal, original: Option<&str>) -> bool {
    match principal {
        Principal::Signed { program, .. } => names_shared_runtime(program),
        Principal::Unsigned { image_name, .. } => {
            names_shared_runtime(image_name) || original.is_some_and(names_shared_runtime)
        }
        Principal::Packaged { family, .. } => {
            starts_with_ignore_case(family, "PythonSoftwareFoundation.Python.")
        }
    }
}

fn names_shared_runtime(program: &str) -> bool {
    let stem = program
        .rsplit_once('.')
        .filter(|(_, extension)| extension.eq_ignore_ascii_case("exe"))
        .map(|(stem, _)| stem);
    SHARED_RUNTIMES
        .iter()
        .any(|runtime| program.eq_ignore_ascii_case(runtime))
        || stem.is_some_and(|stem| {
            starts_with_ignore_case(stem, "AutoHotkey")
                || names_edition(stem, "perl", &[])
                || names_edition(stem, "wish", &['t', 's', 'g'])
                || names_edition(stem, "pypy", &['w'])
        })
}

/// Whether `stem` is `name`, or `name` with a version and the letters for the
/// ways to build it, as in `wish86t` and `pypy3.12w`.
fn names_edition(stem: &str, name: &str, builds: &[char]) -> bool {
    starts_with_ignore_case(stem, name)
        && stem[name.len()..]
            .trim_start_matches(|part: char| part.is_ascii_digit() || part == '.')
            .chars()
            .all(|letter| builds.contains(&letter.to_ascii_lowercase()))
}

const PUBLISHER_LINE: &str = "\npublisher=";

/// The requirement an approval of a verified package binds to: its
/// `win-package:` principal and its publisher. A same-named package from
/// another publisher does not satisfy it.
pub fn package_requirement(principal: &Principal, publisher: &str) -> Option<String> {
    (matches!(principal, Principal::Packaged { .. }) && !publisher.trim().is_empty())
        .then(|| format!("{principal}{PUBLISHER_LINE}{publisher}"))
}

/// Whether `requirement` has the shape `package_requirement` produces. Only
/// the package check produces one; this reads the shape, not a verification.
pub fn is_package_requirement(requirement: &str) -> bool {
    requirement
        .split_once(PUBLISHER_LINE)
        .is_some_and(|(principal, publisher)| {
            !publisher.trim().is_empty()
                && !publisher.contains('\n')
                && matches!(principal.parse(), Ok(Principal::Packaged { .. }))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_tiers_round_trip_encoded_fields() {
        let field = "Å%/\\:;!\n\u{85}".to_owned();
        for principal in [
            Principal::Signed {
                root: [0xaf; 32],
                cn: field.clone(),
                organization: field.clone(),
                program: field.clone(),
            },
            Principal::Packaged {
                family: field.clone(),
                application: field.clone(),
            },
            Principal::Unsigned {
                sha256: [0x10; 32],
                image_name: field,
            },
        ] {
            let encoded = principal.to_string();
            assert!(
                encoded.contains("Å%25%2F%5C%3A%3B%21%0A%C2%85"),
                "{encoded}"
            );
            assert_eq!(encoded.parse(), Ok(principal));
            assert!(encoded.replace("%2F", "%2f").parse::<Principal>().is_err());
            assert!(encoded.replace("%2F", "/").parse::<Principal>().is_err());
        }
    }

    #[test]
    fn sign_in_lock_and_protection_packages_are_protected_from_any_publisher() {
        for family in [
            "Microsoft.LockApp_cw5n1h2txyewy",
            "Microsoft.AAD.BrokerPlugin_cw5n1h2txyewy",
            "Microsoft.Windows.CloudExperienceHost_cw5n1h2txyewy",
            "Microsoft.CredDialogHost_cw5n1h2txyewy",
            "Microsoft.AccountsControl_cw5n1h2txyewy",
            "Microsoft.Windows.SecHealthUI_cw5n1h2txyewy",
            "Microsoft.SecHealthUI_8wekyb3d8bbwe",
            "Microsoft.BioEnrollment_cw5n1h2txyewy",
            "Microsoft.Windows.Apprep.ChxApp_cw5n1h2txyewy",
            "Microsoft.Windows.ParentalControls_cw5n1h2txyewy",
            "Microsoft.Windows.AssignedAccessLockApp_cw5n1h2txyewy",
            "Microsoft.Windows.SecureAssessmentBrowser_cw5n1h2txyewy",
            "Microsoft.YourPhone_8wekyb3d8bbwe",
            "microsoft.lockapp_0000000000000",
        ] {
            assert!(protected_package(family), "{family}");
            assert!(protected_surface(&Principal::Packaged {
                family: family.into(),
                application: "App".into(),
            }));
        }
        for family in [
            "windows.immersivecontrolpanel_cw5n1h2txyewy",
            "Microsoft.WindowsCalculator_8wekyb3d8bbwe",
            "Microsoft.LockAppX_cw5n1h2txyewy",
            "MicrosoftWindows.Client.CBS_cw5n1h2txyewy",
        ] {
            assert!(!protected_package(family), "{family}");
        }
        for image in [
            "SearchHost.exe",
            "textinputhost.exe",
            "explorer.exe",
            "CredentialUIBroker.exe",
        ] {
            assert!(shell_image(image), "{image}");
            assert!(protected_surface(&Principal::Unsigned {
                sha256: [0; 32],
                image_name: image.into(),
            }));
        }
        assert!(!shell_image("SystemSettings.exe"));
    }

    fn signed(organization: &str, program: &str) -> Principal {
        Principal::Signed {
            root: [1; 32],
            cn: "Publisher".into(),
            organization: organization.into(),
            program: program.into(),
        }
    }

    #[test]
    fn a_script_host_that_microsoft_signed_is_known_by_its_original_name() {
        for program in
            SYSTEM_SCRIPT_HOSTS
                .iter()
                .chain(&["Cmd.Exe", "PowerShell.EXE", "pwsh.exe", "pwsh.dll"])
        {
            assert!(
                signed_script_host(&signed("Microsoft Corporation", program)),
                "{program}"
            );
            assert!(
                !signed_script_host(&signed("Contoso", program)),
                "{program}"
            );
        }
        assert!(!signed_script_host(&signed(
            "Microsoft Corporation",
            "notepad.exe"
        )));
        assert!(!signed_script_host(&Principal::Unsigned {
            sha256: [0; 32],
            image_name: "cmd.exe".into(),
        }));
    }

    fn unsigned(image_name: &str) -> Principal {
        Principal::Unsigned {
            sha256: [0; 32],
            image_name: image_name.into(),
        }
    }

    #[test]
    fn an_unsigned_script_host_is_known_by_the_original_name_it_states() {
        let renamed = unsigned("tool.exe");
        for original in ["Cmd.Exe", "PowerShell.EXE", "pwsh.dll"] {
            assert!(unsigned_script_host(&renamed, Some(original)), "{original}");
            // A signer of its own makes it that publisher's program.
            assert!(!unsigned_script_host(
                &signed("Contoso", original),
                Some(original)
            ));
        }
        for original in [None, Some("tool.exe")] {
            for name in ["tool.exe", "cmd.exe"] {
                assert!(!unsigned_script_host(&unsigned(name), original), "{name}");
            }
        }
    }

    #[test]
    fn an_unsigned_runtime_is_known_by_its_file_name_or_the_name_it_states() {
        for original in ["perl.exe", "Node.exe", "wish86t.exe", "AutoHotkey64.exe"] {
            assert!(
                shared_runtime(&unsigned("editor.exe"), Some(original)),
                "{original}"
            );
        }
        // A name it states never makes a runtime an ordinary app.
        assert!(shared_runtime(&unsigned("perl.exe"), Some("editor.exe")));
        assert!(shared_runtime(&unsigned("perl.exe"), None));
        assert!(!shared_runtime(&unsigned("editor.exe"), Some("editor.exe")));
        assert!(!shared_runtime(&unsigned("editor.exe"), None));
    }

    #[test]
    fn a_runtime_that_many_apps_share_is_known_by_its_signed_name() {
        for program in SHARED_RUNTIMES.iter().chain(&[
            "JavaW.EXE",
            "AutoHotkey.exe",
            "autohotkey64.exe",
            "AutoHotkeyU64.exe",
            "perl.exe",
            "perl5.44.0.exe",
            "wish.exe",
            "wish86t.exe",
            "WISH90.exe",
            "pypy.exe",
            "pypyw.exe",
            "pypy3.exe",
            "pypy3.12w.exe",
        ]) {
            assert!(
                shared_runtime(&signed("Contoso", program), None),
                "{program}"
            );
            // Git for Windows comes with an unsigned perl.exe.
            let unsigned = Principal::Unsigned {
                sha256: [0; 32],
                image_name: (*program).into(),
            };
            assert!(shared_runtime(&unsigned, None), "{program}");
        }
        for program in [
            "javaws.exe",
            "AutoHotkey.dll",
            "code.exe",
            "é.exe",
            "py",
            "wishlist.exe",
            "wish86x.exe",
            "wish86t.dll",
            "AutoIt3Help.exe",
        ] {
            assert!(
                !shared_runtime(&signed("Contoso", program), None),
                "{program}"
            );
        }
        for (family, shared) in [
            ("PythonSoftwareFoundation.Python.3.12_qbz5n2kfra8p0", true),
            (
                "PythonSoftwareFoundation.PythonManager_qbz5n2kfra8p0",
                false,
            ),
            ("Microsoft.WindowsCalculator_8wekyb3d8bbwe", false),
        ] {
            let package = Principal::Packaged {
                family: family.into(),
                application: "Python".into(),
            };
            assert_eq!(shared_runtime(&package, None), shared, "{family}");
        }
    }

    #[test]
    fn package_requirements_bind_the_publisher() {
        let calculator = Principal::Packaged {
            family: "Microsoft.WindowsCalculator_8wekyb3d8bbwe".into(),
            application: "App".into(),
        };
        let microsoft = package_requirement(&calculator, "CN=Microsoft Corporation").unwrap();
        assert_eq!(
            microsoft,
            "win-package:Microsoft.WindowsCalculator_8wekyb3d8bbwe!App\npublisher=CN=Microsoft Corporation"
        );
        assert!(is_package_requirement(&microsoft));
        assert_ne!(
            package_requirement(&calculator, "CN=Someone Else").unwrap(),
            microsoft
        );
        assert_eq!(package_requirement(&calculator, " "), None);
        let signed = Principal::Signed {
            root: [1; 32],
            cn: "Publisher".into(),
            organization: String::new(),
            program: "app.exe".into(),
        };
        assert_eq!(package_requirement(&signed, "CN=Publisher"), None);
        for not_a_package in [
            calculator.to_string(),
            format!("{signed}\npublisher=CN=Publisher"),
            format!("{calculator}\npublisher="),
            format!("{microsoft}\nextra"),
            "identifier \"com.example\" and anchor apple generic".into(),
        ] {
            assert!(!is_package_requirement(&not_a_package), "{not_a_package}");
        }
    }
}
