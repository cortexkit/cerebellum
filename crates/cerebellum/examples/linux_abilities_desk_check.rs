//! In a signed-in Ubuntu 24.04 GNOME session with Evolution Data Server running, this probe creates a local scratch calendar (three events, one recurring), task list (two tasks), and address book (three contacts) on the session bus, then removes them. Install `python3-gi gir1.2-edataserver-1.2 gir1.2-ecal-2.0 gir1.2-ebook-1.2 gir1.2-ebookcontacts-1.2 gir1.2-ical-3.0`. From the checkout, run `install -d -m 700 /tmp/cereb-desk && scratch=$(mktemp -d /tmp/cereb-desk/abilities.XXXXXX) && CK_DESK_PROBE_APPROVED=1 XDG_DATA_HOME="$scratch" cargo run --locked -p cerebellum --features desk-probe --example linux_abilities_desk_check -- --approve-desk-probe`. Read the rows in `/tmp/cereb-desk/run-linux-abilities-*.log`.

#[cfg(not(target_os = "linux"))]
fn main() {
    std::process::exit(2);
}

#[cfg(target_os = "linux")]
#[path = "linux_abilities_desk_check/run.rs"]
mod linux;

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    linux::main()
}
