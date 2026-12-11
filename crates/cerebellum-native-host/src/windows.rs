use crate::relay::{establish_session, relay};
use crate::windows_check::IdentityCheck;
use cerebellum_bridge_protocol::windows::{
    attest_parent, current_user_sid, observe_server_peer, VerifyingKey,
};
use cerebellum_bridge_protocol::{classify_bridge_gate, windows_pipe_name};
use std::ffi::OsString;
use std::io;
use std::time::{Duration, Instant};

mod pipe;
#[cfg(feature = "bridge-test-identities")]
mod test_hooks;

const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);

pub(super) fn build_key() -> io::Result<VerifyingKey> {
    classify_bridge_gate(
        option_env!("CEREBELLUM_WINDOWS_USER_BROWSER_REVIEW_REVISION"),
        option_env!("CEREBELLUM_BRIDGE_PEER_PUBLIC_KEY"),
    )
    .ok_or_else(crate::unbound_gate)
}

pub(super) fn run(key: VerifyingKey) -> io::Result<()> {
    let origin = crate::extension_origin(std::env::args_os())?;
    #[cfg(feature = "bridge-test-identities")]
    test_hooks::record_chrome_stdio();
    let (parent, name, deadline) = IdentityCheck::Parent.on_worker(move || {
        #[cfg(feature = "bridge-test-identities")]
        test_hooks::checkpoint("step-1")?;
        let name = pipe_name()?;
        let parent = attest_parent(&key);
        #[cfg(feature = "bridge-test-identities")]
        let parent = parent.inspect_err(crate::ci_diagnostics::parent_refusal);
        let parent = parent?;
        Ok((parent, name, Instant::now() + CONNECT_TIMEOUT))
    })?;
    let session = establish_session(
        origin,
        || Ok(parent.attestation().clone()),
        || pipe::connect(&name, deadline, || parent.check_before_connect()),
        |connection: &PipeConnection| {
            let handle = connection.handle()?;
            let timestamp = connection.timestamp();
            IdentityCheck::Peer.on_worker(move || {
                #[cfg(feature = "bridge-test-identities")]
                test_hooks::checkpoint("step-2")?;
                let peer =
                    observe_server_peer(handle.as_ref(), timestamp).map_err(io::Error::other)?;
                drop(handle);
                peer.verify_cerebellum(&key)
            })
        },
    );
    #[cfg(feature = "bridge-test-identities")]
    let session = session.inspect_err(crate::ci_diagnostics::handshake_failure);
    let (stream, epoch) = session?;
    drop(parent);
    relay(stream, epoch, io::stdin(), &mut io::stdout().lock()).into_result()
}

fn pipe_name() -> io::Result<OsString> {
    #[cfg(feature = "bridge-test-identities")]
    if let Some(name) = test_hooks::pipe_override()? {
        return Ok(name);
    }
    Ok(windows_pipe_name(&current_user_sid()?).into())
}

#[cfg(all(test, feature = "bridge-test-identities"))]
pub(crate) use pipe::test_pair;
use pipe::PipeConnection;
