use cortexkit_cli_output::{errln, outln};
use std::ffi::OsString;
use std::process::ExitCode;

/// Print the usage to stdout and exit 0.
///
/// Runs before anything else (no registration, no native-messaging read), so
/// it works without a Chrome parent: setup can run it before publishing it.
fn print_usage() {
    let usage = concat!(
        "ck-cerebellum-native-host: connect Chrome to CortexKit for the current user.\n",
        "Usage: ck-cerebellum-native-host [option]\n",
        "  (no option)  Run the native-messaging relay; Chrome starts this program, not people.\n",
        "  --register   Register this program with Chrome for the current user and exit.\n",
        "  --unregister Remove this program's entry from Chrome for the current user and exit.\n",
        "  --version    Print the version and exit.\n",
        "  --help, -h   Print this usage and exit."
    );
    outln!("{usage}");
}

fn print_version() {
    let version = concat!("ck-cerebellum-native-host ", env!("CARGO_PKG_VERSION"));
    let revision = env!("CEREBELLUM_BUILD_REV");
    let suffix = if env!("CEREBELLUM_BUILD_TREE") == "clean" && revision != "unknown" {
        format!(" ({revision})")
    } else {
        String::new()
    };
    outln!("{version}{suffix}");
}

/// Refuse a bad command line by name and point at `--help`.
///
/// Errors go to stderr and exit non-zero; stdout carries native-messaging
/// frames once the relay runs, so refusals stay silent there.
fn refuse(reason: &str) -> ExitCode {
    errln!("{reason}");
    errln!("See 'ck-cerebellum-native-host --help' for usage.");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    // First, so that a DLL planted beside this program is never loaded.
    #[cfg(windows)]
    if cerebellum_windows::search_dlls_in_system32_only().is_err() {
        return ExitCode::FAILURE;
    }
    // Setup probes the executable without Chrome. These exact one-shot
    // invocations finish before native messaging reserves stdout for frames.
    // Anything after the program name that starts with `-` is a flag; anything
    // else is Chrome's extension-origin argument and starts the relay (Chrome
    // may append its own flags, such as `--parent-window`, after the origin).
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let wants_help = |rest: &[OsString]| rest.iter().any(|arg| arg == "--help" || arg == "-h");
    match args.first().map(|arg| arg.as_os_str()) {
        Some(first) if first == "--help" || first == "-h" => {
            print_usage();
            return ExitCode::SUCCESS;
        }
        Some(first) if first == "--version" || first == "--register" || first == "--unregister" => {
            if wants_help(&args[1..]) {
                print_usage();
                return ExitCode::SUCCESS;
            }
            if args.len() == 1 {
                if first == "--version" {
                    print_version();
                    return ExitCode::SUCCESS;
                }
                if first == "--register" {
                    if let Err(reason) = cerebellum_native_host::check_build_gate() {
                        errln!("{reason}");
                        return ExitCode::from(2);
                    }
                }
                #[cfg(any(target_os = "linux", target_os = "macos", windows))]
                {
                    use cerebellum_native_host::registration;

                    if first == "--unregister" {
                        let Err(reasons) = registration::unregister_running_executable() else {
                            return ExitCode::SUCCESS;
                        };
                        for reason in reasons {
                            errln!("ck-cerebellum-native-host --unregister: {reason}");
                        }
                        return ExitCode::FAILURE;
                    }
                    return match registration::register_running_executable() {
                        Ok(registration::Registration::Registered(_)) => ExitCode::SUCCESS,
                        #[cfg(target_os = "macos")]
                        Ok(registration::Registration::ChromeNotOpened) => {
                            outln!("Google Chrome wasn't opened yet. Open it once; Browser and Computer Use connects to it by itself afterwards.");
                            ExitCode::SUCCESS
                        }
                        Err(reason) => {
                            errln!("ck-cerebellum-native-host --register: {reason}");
                            ExitCode::FAILURE
                        }
                    };
                }
                #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
                {
                    errln!("native messaging registration is unavailable on this platform");
                    return ExitCode::FAILURE;
                }
            }
            let extra = &args[1];
            if extra.to_str().is_some_and(|text| text.starts_with('-')) {
                return refuse(&format!("unknown option \"{}\"", extra.to_string_lossy()));
            }
            return refuse(&format!(
                "unexpected argument \"{}\"",
                extra.to_string_lossy()
            ));
        }
        Some(first) if first.to_str().is_some_and(|text| text.starts_with('-')) => {
            return refuse(&format!("unknown option \"{}\"", first.to_string_lossy()));
        }
        _ => {}
    }

    if cerebellum_native_host::run().is_ok() {
        ExitCode::SUCCESS
    } else {
        // Native messaging reserves stdout for frames; refusals stay silent on stderr too.
        ExitCode::FAILURE
    }
}
