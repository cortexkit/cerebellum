//! Read only the unauthenticated startup frame from a staged helper.
#![forbid(unsafe_code)]

#[cfg(target_os = "macos")]
mod macos {
    use std::{env, io, path, process::ExitCode, time::Duration};

    use cerebellum::ability_helper::{read_frame, Channel, Reply, REPLY_MAX};
    use cerebellum_macos::{spawn_barred_socket, terminate_exact_generation};

    const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

    pub fn main() -> ExitCode {
        let args: Vec<_> = env::args_os().skip(1).collect();
        let [helper, expected] = args.as_slice() else {
            eprintln!("usage: ability_helper_hello <helper path> <expected revision>");
            return ExitCode::from(2);
        };
        let Some(expected) = expected.to_str() else {
            eprintln!("ability_helper_hello: expected revision is not UTF-8");
            return ExitCode::from(2);
        };
        // The socket launcher requires an absolute path. Keep the staging hard
        // link's name rather than looking up an executable on PATH.
        match path::absolute(helper).and_then(|path| probe(&path, expected)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("ability_helper_hello: {helper:?}: {error}");
                ExitCode::FAILURE
            }
        }
    }

    fn probe(helper: &path::Path, expected: &str) -> io::Result<()> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (barred, socket) = spawn_barred_socket(helper, &[])
            .map_err(|error| io::Error::other(format!("spawn helper: {error:?}")))?;
        socket.set_nonblocking(true)?;
        let mut socket = {
            let _runtime = runtime.enter();
            tokio::net::UnixStream::from_std(socket)?
        };

        // This probe sends no requests, so it only needs the hello that the
        // helper sends before checking its peer's production identity.
        let mut child = barred
            .release()
            .map_err(|error| io::Error::other(format!("release helper: {error:?}")))?;
        let result = runtime.block_on(check_hello(&mut socket, expected));

        // Reap even when the frame is malformed, mismatched, or times out.
        // An early exit is already reaped by try_wait_status.
        if child.try_wait_status().is_none() {
            terminate_exact_generation(child.generation())
                .map_err(|error| io::Error::other(format!("kill helper: {error:?}")))?;
            child
                .wait()
                .map_err(|error| io::Error::other(format!("reap helper: {error:?}")))?;
        }
        result
    }

    async fn check_hello(channel: &mut dyn Channel, expected: &str) -> io::Result<()> {
        let reply = tokio::time::timeout(HELLO_TIMEOUT, read_frame(channel, REPLY_MAX))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "no hello within 5 seconds"))??;
        let Reply::Hello { build_commit } = reply else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "expected hello"));
        };
        if build_commit == "unknown" || build_commit != expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("hello reports build commit {build_commit:?}, expected {expected:?}"),
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        #[tokio::test]
        async fn reads_one_hello_without_sending_a_request() {
            let (mut probe, mut helper) = tokio::io::duplex(128);
            let hello = br#"{"type":"hello","build_commit":"expected"}"#;
            helper.write_u32(hello.len() as u32).await.unwrap();
            helper.write_all(hello).await.unwrap();
            helper.write_u8(42).await.unwrap();

            check_hello(&mut probe, "expected").await.unwrap();
            assert_eq!(probe.read_u8().await.unwrap(), 42);
            drop(probe);
            assert_eq!(
                helper.read_u8().await.unwrap_err().kind(),
                io::ErrorKind::UnexpectedEof
            );
        }

        #[tokio::test]
        async fn refuses_wrong_and_unknown_revisions() {
            for (reported, expected) in [("wrong", "expected"), ("unknown", "unknown")] {
                let (mut probe, mut helper) = tokio::io::duplex(128);
                let hello = format!(r#"{{"type":"hello","build_commit":"{reported}"}}"#);
                helper.write_u32(hello.len() as u32).await.unwrap();
                helper.write_all(hello.as_bytes()).await.unwrap();

                let error = check_hello(&mut probe, expected).await.unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::InvalidData);
                assert!(error
                    .to_string()
                    .contains(&format!("build commit {reported:?}")));
            }
        }

        #[tokio::test(start_paused = true)]
        async fn times_out_on_an_incomplete_hello() {
            let (mut probe, mut helper) = tokio::io::duplex(128);
            helper.write_u32(10).await.unwrap();
            helper.write_u8(b'{').await.unwrap();

            let start = tokio::time::Instant::now();
            let error = check_hello(&mut probe, "expected").await.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::TimedOut);
            assert_eq!(start.elapsed(), Duration::from_secs(5));
        }
    }
}

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    macos::main()
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(2)
}
