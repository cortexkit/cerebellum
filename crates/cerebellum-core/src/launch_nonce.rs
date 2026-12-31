//! The launch nonce: the one-time secret the subc daemon gives this process when
//! it spawns it, which HELLO presents to prove the connection comes from the
//! process the daemon started.
//!
//! Channel launches have no nonce: subc-os validates and adopts their private
//! socket before any spawn, setting close-on-exec. The accessors below then
//! omit nonce identity even if a stale nonce variable was inherited.
//!
//! On Unix the daemon hands it over through a pipe on descriptor 3. On Windows
//! it serves it once on a named pipe it creates before starting the module,
//! named in `SUBC_LAUNCH_NONCE_PIPE`. During the transition it also passes the
//! nonce as the `SUBC_LAUNCH_NONCE` environment variable. All of these are read
//! by `subc_os::launch_nonce()` and nothing else: that accessor reads the pipe
//! once, closes it, and caches the value and where it came from for the life of
//! the process. A second, independent reader would find descriptor 3 reused by
//! some unrelated socket or file and read and close that instead.
//!
//! Two consequences for the rest of the module live here as well:
//!
//! - The accessor has to run before the module spawns anything. Until it
//!   reads, the Unix pipe is an ordinary inheritable descriptor (it has to be,
//!   to survive the daemon's exec), and a child spawned earlier would inherit it.
//! - A child must not see the nonce through the environment either. The
//!   accessor deliberately leaves the environment alone (changing it in a
//!   multi-threaded process is unsound), so every `std::process::Command` the
//!   module runs removes every launch-nonce variable through
//!   [`without_launch_nonce`]. The browser launchers in the platform crates need
//!   no such step: they hand the browser an explicit environment built from
//!   scratch, never this process's.

use std::process::Command;

use subc_protocol::manifest::LaunchNonceSource as ProvenanceSource;

/// Read the launch nonce now, so the pipe is closed before anything is spawned.
///
/// The result is cached by the accessor, so it is not needed here: HELLO reads
/// the same cached answer through [`for_hello`] and reports an error there,
/// where it stops the module registering. A failed read is harmless to spawn
/// after: every descriptor the accessor leaves open is one holding no nonce
/// (an empty pipe, or one that is not the daemon's).
pub fn read_before_any_spawn() {
    if !subc_os::registration_channel::supervised() {
        let _ = subc_os::launch_nonce();
    }
}

/// The nonce to present in HELLO, or `None` when the daemon gave none (the
/// module was started by hand). A descriptor that is named but unusable is an
/// error, never a silent fallback to the environment copy.
pub fn for_hello() -> Result<Option<String>, subc_os::LaunchNonceError> {
    if subc_os::registration_channel::supervised() {
        return Ok(None);
    }
    Ok(subc_os::launch_nonce()?.map(|nonce| nonce.value().to_string()))
}

/// The nonce to present as `consumer_identity` when this module opens a route
/// of its own on a legacy nonce launch. A channel launch uses self claims instead.
///
/// The same cached answer HELLO used: the accessor read the pipe once at
/// startup and this never reads it again. Without it the daemon stamps the
/// route `Direct`, and the vault refuses a direct caller. `None` when the
/// daemon gave no nonce (the module was started by hand) or the read failed;
/// a failed read already stopped HELLO, so a registered module never sees it.
pub fn for_consumer_identity() -> Option<String> {
    if subc_os::registration_channel::supervised() {
        return None;
    }
    subc_os::launch_nonce()
        .ok()
        .flatten()
        .map(|nonce| nonce.value().to_string())
}

/// Whether the CortexKit service started this process, and not a person by hand.
pub fn started_by_the_service() -> bool {
    subc_os::registration_channel::supervised() || for_consumer_identity().is_some()
}

/// Where this process read its nonce from, as module provenance reports it
/// (`fd`, `pipe` or `env`). `None` when there is no nonce or it could not be
/// read: then there is no source to claim.
pub fn provenance_source() -> Option<ProvenanceSource> {
    if subc_os::registration_channel::supervised() {
        return None;
    }
    provenance_source_from(
        subc_os::launch_nonce()
            .ok()
            .flatten()
            .map(|nonce| nonce.source()),
    )
}

/// The accessor's source in provenance's own vocabulary. Converted by name
/// rather than by an exhaustive match because both enums may grow: a source
/// this build does not know is passed on as the name the accessor gave it,
/// which is what provenance's forward-compatible variant exists to carry.
fn provenance_source_from(source: Option<subc_os::LaunchNonceSource>) -> Option<ProvenanceSource> {
    source.map(|source| ProvenanceSource::from_wire_name(source.as_str()))
}

/// Keep launch-nonce and registration-channel metadata out of children.
///
/// A child that inherited `SUBC_LAUNCH_NONCE` could present it and be admitted
/// as this module. The other three carry no secret. `SUBC_LAUNCH_NONCE_FD` and
/// `SUBC_LAUNCH_NONCE_PIPE` only say where the nonce was delivered, and a child
/// that inherits them would try to read a descriptor or pipe it was never given.
/// `SUBC_LAUNCH_NONCE_PIPE_FALLBACK` only permits the environment copy, and
/// subc-os requires it to be removed together with that copy. Dropping all four
/// means a child sees no sign of a nonce at all. Registration metadata is also
/// removed so a helper never tries to adopt the module's channel descriptor.
pub fn without_launch_nonce(command: &mut Command) -> &mut Command {
    command
        .env_remove(subc_os::LAUNCH_NONCE_ENV)
        .env_remove(subc_os::LAUNCH_NONCE_FD_ENV)
        .env_remove(subc_os::LAUNCH_NONCE_PIPE_ENV)
        .env_remove(subc_os::LAUNCH_NONCE_PIPE_FALLBACK_ENV)
        .env_remove(subc_os::registration_channel::REGISTRATION_FD_ENV)
        .env_remove(subc_os::registration_channel::REGISTRATION_PIPE_ENV)
        .env_remove(subc_os::registration_channel::DAEMON_PID_ENV)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provenance_names_the_source_the_accessor_reported() {
        assert_eq!(
            provenance_source_from(Some(subc_os::LaunchNonceSource::Fd)),
            Some(ProvenanceSource::Fd)
        );
        assert_eq!(
            provenance_source_from(Some(subc_os::LaunchNonceSource::Env)),
            Some(ProvenanceSource::Env)
        );
        assert_eq!(
            provenance_source_from(Some(subc_os::LaunchNonceSource::Pipe)),
            Some(ProvenanceSource::Pipe)
        );
        assert_eq!(provenance_source_from(None), None);
    }
}
