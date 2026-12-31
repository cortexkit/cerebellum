use std::io;
use std::time::{Duration, Instant};

use cerebellum_windows::{DevToolsPipeReader, DevToolsReadiness, OverlappedPipe};

use crate::browser_launch_readiness::{CdpPipeIo, PipeRead};

/// The overlapped parent ends of a Windows DevTools connection.
pub struct WindowsCdpPipe {
    command: OverlappedPipe,
    response: DevToolsPipeReader,
}

impl WindowsCdpPipe {
    pub fn new(command: OverlappedPipe, response: DevToolsPipeReader) -> Self {
        Self { command, response }
    }

    pub fn readiness(&self) -> DevToolsReadiness {
        self.response.readiness()
    }

    /// Recover exclusive ownership of each pipe end, so either can be closed
    /// without closing the other.
    pub fn into_ends(self) -> (OverlappedPipe, DevToolsPipeReader) {
        (self.command, self.response)
    }
}

impl CdpPipeIo for WindowsCdpPipe {
    fn write_frame(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.write_frame_until(bytes, Instant::now() + super::COMMAND_TIMEOUT)
    }

    fn write_frame_until(&mut self, bytes: &[u8], deadline: Instant) -> io::Result<()> {
        // Limit each Windows named-pipe transfer to the pipe quota.
        // Every chunk shares the frame's original, absolute deadline.
        for mut chunk in bytes.chunks(65_536) {
            while !chunk.is_empty() {
                let result = self.command.write(chunk, Some(deadline));
                #[cfg(all(any(test, browser_fixtures), windows_agent_browser_reviewed))]
                if let Err(error) = &result {
                    crate::windows_launch::launch_trace::report_failure(
                        "DevTools command pipe write",
                        error,
                    );
                }
                let count = result?;
                if count == 0 {
                    #[cfg(all(any(test, browser_fixtures), windows_agent_browser_reviewed))]
                    crate::windows_launch::launch_trace::report_failure(
                        "DevTools command pipe write",
                        io::ErrorKind::WriteZero,
                    );
                    return Err(io::ErrorKind::WriteZero.into());
                }
                chunk = &chunk[count..];
            }
        }
        Ok(())
    }

    fn read(&mut self, destination: &mut [u8]) -> io::Result<PipeRead> {
        if destination.is_empty() {
            return Ok(PipeRead::WouldBlock);
        }
        match self.response.try_read(destination) {
            Ok(0) => {
                #[cfg(all(any(test, browser_fixtures), windows_agent_browser_reviewed))]
                crate::windows_launch::launch_trace::report_failure(
                    "DevTools response pipe EOF",
                    (),
                );
                Ok(PipeRead::Closed)
            }
            Ok(count) => Ok(PipeRead::Bytes(count)),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(PipeRead::WouldBlock),
            Err(error) => {
                #[cfg(all(any(test, browser_fixtures), windows_agent_browser_reviewed))]
                crate::windows_launch::launch_trace::report_failure(
                    "DevTools response pipe read",
                    &error,
                );
                Err(error)
            }
        }
    }

    fn wait_readable(&mut self, limit: Duration) -> io::Result<()> {
        // The read that found nothing left one armed, which signals this event.
        self.response.readiness().wait_for(limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cerebellum_windows::PreparedDevToolsPipe;
    use std::io::Write;

    #[test]
    fn a_wait_ends_when_chrome_answers() {
        const LIMIT: Duration = Duration::from_secs(60);
        let (command, response, _child_command, mut child_response) =
            PreparedDevToolsPipe::new().unwrap().into_local_test_ends();
        let mut pipe = WindowsCdpPipe::new(command, response);
        assert!(matches!(pipe.read(&mut [0]).unwrap(), PipeRead::WouldBlock));
        let answer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            child_response.write_all(b"xy").unwrap();
            child_response
        });
        let started = Instant::now();
        pipe.wait_readable(LIMIT).unwrap();
        assert!(started.elapsed() < LIMIT, "the wait ran to its limit");
        let mut bytes = [0; 2];
        assert!(matches!(pipe.read(&mut bytes).unwrap(), PipeRead::Bytes(2)));
        assert_eq!(&bytes, b"xy");
        // Nothing more is there, so the next wait ends at its limit.
        assert!(matches!(
            pipe.read(&mut bytes).unwrap(),
            PipeRead::WouldBlock
        ));
        pipe.wait_readable(Duration::from_millis(1)).unwrap();
        assert!(matches!(
            pipe.read(&mut bytes).unwrap(),
            PipeRead::WouldBlock
        ));
        drop(answer.join().unwrap());
    }

    #[test]
    fn windows_cdp_reads_buffered_bytes_then_reports_closed() {
        let (command, response, _child_command, mut child_response) =
            PreparedDevToolsPipe::new().unwrap().into_local_test_ends();
        let mut pipe = WindowsCdpPipe::new(command, response);
        assert!(matches!(pipe.read(&mut [0]).unwrap(), PipeRead::WouldBlock));
        child_response.write_all(b"xy").unwrap();
        drop(child_response);

        let deadline = Instant::now() + Duration::from_secs(2);
        for expected in *b"xy" {
            let mut byte = [0];
            loop {
                match pipe.read(&mut byte).unwrap() {
                    PipeRead::WouldBlock if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    PipeRead::Bytes(1) => break,
                    other => panic!("expected buffered data, got {other:?}"),
                }
            }
            assert_eq!(byte, [expected]);
        }
        // Closing a named pipe writer reports a broken pipe on ReadFile.
        // Once normalized, EOF stays closed instead of arming a new read.
        for _ in 0..2 {
            assert!(matches!(pipe.read(&mut [0]).unwrap(), PipeRead::Closed));
        }
    }
}
