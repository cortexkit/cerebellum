use std::{io, path::PathBuf};

/// Twenty milliseconds lie between two reads. On a busy computer a process can take more
/// than a second to end.
const RETRIES: usize = 150;

#[derive(Debug)]
pub(super) enum CommandLine {
    Read(Vec<u16>),
    Recovered(Vec<u16>, String),
    Exited(String),
}

pub(super) fn read_member_command_line(
    mut command_line: impl FnMut() -> io::Result<Vec<u16>>,
    image_path: impl FnOnce() -> io::Result<PathBuf>,
    mut exit_signaled: impl FnMut() -> io::Result<bool>,
    mut wait_before_retry: impl FnMut(),
) -> Result<CommandLine, String> {
    let mut read = || match command_line() {
        Ok(line) if line.is_empty() => Err(io::Error::other("empty command line")),
        reading => reading,
    };
    let mut error = match read() {
        Ok(line) => return Ok(CommandLine::Read(line)),
        Err(error) => error,
    };
    // The image can help diagnose a failed read, but chrome.exe is shared by
    // renderers, utility processes, and the bundled Windows Crashpad handler.
    let evidence = format!(
        "first command-line read: {error}; image: {:?}",
        image_path()
    );
    // A terminating process can lose its command line before the process
    // object signals. Recheck the retained object, never a PID reopened later.
    let mut retries_left = RETRIES;
    loop {
        match exit_signaled() {
            Ok(true) => return Ok(CommandLine::Exited(evidence)),
            Ok(false) => {}
            Err(exit_error) => return Err(format!("exit check failed: {exit_error}; {evidence}")),
        }
        if retries_left == 0 {
            return Err(format!(
                "still live; last command-line read: {error}; {evidence}"
            ));
        }
        retries_left -= 1;
        wait_before_retry();
        match read() {
            Ok(line) => return Ok(CommandLine::Recovered(line, evidence)),
            Err(read_error) => error = read_error,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chrome_image() -> io::Result<PathBuf> {
        Ok(PathBuf::from(r"C:\fixture\chrome.exe"))
    }

    #[test]
    fn readable_command_line_does_not_need_fallback() {
        let line: Vec<u16> = "chrome.exe --type=renderer".encode_utf16().collect();
        let reading = read_member_command_line(
            || Ok(line.clone()),
            || panic!("a readable command line needs no image query"),
            || panic!("a readable command line needs no exit check"),
            || panic!("a readable command line needs no retry"),
        )
        .unwrap();
        assert!(matches!(reading, CommandLine::Read(read) if read == line));
    }

    #[test]
    fn command_line_denied_while_member_is_exiting() {
        let mut exit_checks = [false, true].into_iter();
        let reading = read_member_command_line(
            || Err(io::Error::from_raw_os_error(5)),
            chrome_image,
            || Ok(exit_checks.next().unwrap()),
            || {},
        )
        .unwrap();
        let CommandLine::Exited(evidence) = reading else {
            panic!("expected a confirmed exit, got {reading:?}");
        };
        assert!(evidence.contains("chrome.exe"), "{evidence}");
        assert!(exit_checks.next().is_none());
    }

    #[test]
    fn recovered_renderer_command_line_is_still_available_for_classification() {
        let renderer: Vec<u16> = "chrome.exe --type=renderer".encode_utf16().collect();
        let mut reads = [Ok(Vec::new()), Ok(renderer.clone())].into_iter();
        let reading =
            read_member_command_line(|| reads.next().unwrap(), chrome_image, || Ok(false), || {})
                .unwrap();
        let CommandLine::Recovered(line, evidence) = reading else {
            panic!("expected a recovered command line, got {reading:?}");
        };
        assert_eq!(line, renderer);
        assert!(evidence.contains("empty command line"), "{evidence}");
    }

    #[test]
    fn command_line_denied_for_a_still_live_member_is_an_error() {
        let error = read_member_command_line(
            || Err(io::Error::from_raw_os_error(5)),
            chrome_image,
            || Ok(false),
            || {},
        )
        .unwrap_err();
        assert!(error.starts_with("still live;"), "{error}");
        assert!(error.contains("chrome.exe"), "{error}");
    }
}
