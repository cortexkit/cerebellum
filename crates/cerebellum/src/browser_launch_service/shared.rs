use std::{ffi::OsString, path::Path};

#[doc(hidden)]
pub fn browser_launch_arguments(
    profile_directory: &Path,
    crash_dumps_directory: &Path,
) -> Vec<OsString> {
    // Config-load probing uses this constructor too: wrappers may branch on
    // flags, so a probe must preserve the production argument shape exactly.
    vec![
        OsString::from("--remote-debugging-pipe"),
        path_switch("--user-data-dir=", profile_directory),
        path_switch("--crash-dumps-dir=", crash_dumps_directory),
        OsString::from("--no-first-run"),
        OsString::from("--no-default-browser-check"),
        // Chrome's own startup window opens in the foreground and takes focus
        // from the user's frontmost application (measured on macOS 27 with
        // Chrome 153: at 3.7 s after launch). Without it the browser runs with
        // no window until navigation creates the route's page as a background
        // target, which opens a visible window without taking focus. The
        // readiness handshake is `Browser.getVersion` and needs no page. The
        // flag has the same meaning for Chromium on Linux.
        OsString::from("--no-startup-window"),
        // `--remote-debugging-pipe` alone turns on Blink's AutomationControlled
        // feature, which sets `navigator.webdriver` to true on every page, and
        // Cloudflare's human verification refuses such a browser. A person
        // signing in through `browser.capture_login` or `browser.present`
        // then cannot get past it. Measured on macOS with Chrome 154
        // (2026-10-01), on a real Cloudflare challenge page
        // (scrapingcourse.com/cloudflare-challenge), one change at a time:
        // without this flag `navigator.webdriver` was true and the page stayed
        // on "Just a moment..." in every run, with no polling, with
        // browser-level polling only, and with nothing attached to the page at
        // all. With it, `navigator.webdriver` was false and the page passed in
        // every run, including with the handoff's page-level polling and
        // with `Runtime.enable`. The flag changes only that feature;
        // `examples/turnstile_probe.rs` repeats the measurement.
        OsString::from("--disable-blink-features=AutomationControlled"),
    ]
}

/// Default capacity for durable browser-launch audit records.
///
/// Sized from a 1,000-launch audit horizon, against entries measured on a real
/// journal rather than a fixture. Twenty-six field-written v2 entries run 8,782
/// to 10,963 bytes with a median of 9,018 -- about 44% larger than the 6,266-byte
/// test fixture, because a real launch carries longer paths and fuller
/// attestations. 64 MiB therefore buys roughly 7,400 launches at the median and
/// 6,100 at the largest entry seen, both comfortably past the horizon.
///
/// Quote the field numbers when re-sizing this. The fixture is representative of
/// shape and not of size, and sizing against it would overstate capacity by that
/// 44% in the direction that runs out sooner than the comment promises.
const LAUNCH_JOURNAL_RETENTION_BYTES: u64 = 64 * 1024 * 1024;

/// Public for the restore drill, for the same reason as
/// `production_profile_lifecycle`: the drill opens the launch journal with the
/// bounds production uses, not a copy of them.
#[doc(hidden)]
pub fn launch_journal_config() -> cerebellum_core::journal::JournalConfig {
    cerebellum_core::journal::JournalConfig {
        journal_retention_bytes: LAUNCH_JOURNAL_RETENTION_BYTES,
        journal_max_entry_bytes: 1024 * 1024,
    }
}

fn path_switch(prefix: &str, directory: &Path) -> OsString {
    #[cfg(unix)]
    {
        format!("{prefix}{}", directory.to_string_lossy()).into()
    }
    #[cfg(windows)]
    {
        let mut argument = OsString::from(prefix);
        argument.push(directory);
        argument
    }
}
