//! Reads what the keys type in the person's keyboard layout, by asking a
//! short-lived copy of this program.
//!
//! macOS allows its layout functions only on a process's main thread, and in
//! a process without an event loop they keep describing the layout of the first
//! call, however often the person switches. This module is such a process. A
//! copy that has just started has a free main thread and sees the layout as it
//! is now, and if a system function crashes, only the copy is gone.

use std::{
    ffi::OsString,
    io::{self, Read, Write},
    path::Path,
    process::{self, ExitCode},
    sync::Arc,
    time::Instant,
};

use cerebellum_computer::platform::key_layout::KeyboardLayout;
use cerebellum_computer::platform::macos::KeyboardLayoutReader;
use cerebellum_macos::{executed_image_identity, installed_image_identity, ExecutedImageIdentity};

const ARG: &str = "--keyboard-layout-copy";

/// The copy's side: print one layout and end. `None` when the arguments ask
/// for something else. Internal, not a management operation or a tool.
pub fn keyboard_layout_entry(args: &[OsString]) -> Option<ExitCode> {
    entry(
        args,
        |identifier| {
            KeyboardLayout::from_characters(cerebellum_macos::keyboard_layout_characters(
                identifier,
            )?)
        },
        io::stdout().lock(),
    )
}

fn entry(
    args: &[OsString],
    read: impl FnOnce(Option<&str>) -> Option<KeyboardLayout>,
    mut output: impl Write,
) -> Option<ExitCode> {
    let named = |arg: &OsString| {
        let rest = arg.to_str()?.strip_prefix(ARG)?;
        if rest.is_empty() {
            return Some(None);
        }
        Some(Some(rest.strip_prefix('=')?.to_owned()))
    };
    let identifier = args.iter().find_map(named)?;
    if args.len() != 1 {
        return Some(ExitCode::from(2));
    }
    let printed = read(identifier.as_deref()).is_some_and(|layout| {
        output
            .write_all(&layout.encode())
            .and_then(|()| output.flush())
            .is_ok()
    });
    Some(if printed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

#[doc(hidden)]
pub fn keyboard_layout_reader() -> KeyboardLayoutReader {
    KeyboardLayoutReader(Arc::new(|identifier, deadline| {
        // A unit test runs in a test binary, which answers nothing.
        if cfg!(test) {
            return None;
        }
        let executable = std::env::current_exe().ok()?;
        let running = executed_image_identity(process::id()).ok()?;
        // After an update the file is another program, which may answer
        // differently or not at all.
        if installed_image_identity(&executable).as_ref() != Some(&running) {
            return None;
        }
        keyboard_layout_from_copy(&executable, &running, identifier, deadline)
    }))
}

/// Start `executable` if it still is `expected`, and read the layout it prints.
#[doc(hidden)]
pub fn keyboard_layout_from_copy(
    executable: &Path,
    expected: &ExecutedImageIdentity,
    identifier: Option<&str>,
    deadline: Instant,
) -> Option<KeyboardLayout> {
    let argument = identifier.map_or_else(|| ARG.into(), |name| format!("{ARG}={name}").into());
    let (child, output) =
        cerebellum_macos::spawn_barred_stdout_until(executable, argument, deadline).ok()?;
    // The file can be replaced after it was compared. The copy runs its first
    // instruction only after this comparison.
    if executed_image_identity(child.generation().pid)
        .ok()
        .as_ref()
        != Some(expected)
    {
        return None;
    }
    let mut child = child.release().ok()?;
    let remaining = deadline.checked_duration_since(Instant::now())?;
    // The answer fits into the stream's buffer, so the copy never waits for a
    // reader before it ends.
    if !child.watch_exit().ok()?.wait(remaining).ok()? || child.try_wait_status() != Some(0) {
        return None;
    }
    let mut bytes = Vec::new();
    output
        .take(KeyboardLayout::ENCODED_LENGTH as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    KeyboardLayout::decode(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some_layout() -> KeyboardLayout {
        KeyboardLayout::from_characters((0..16 * 128).collect()).unwrap()
    }

    #[test]
    fn the_copy_prints_the_layout_it_was_asked_for_and_nothing_else() {
        for (argument, expected) in [
            (ARG.to_owned(), None),
            (
                format!("{ARG}=com.apple.keylayout.French"),
                Some("com.apple.keylayout.French"),
            ),
        ] {
            let mut output = Vec::new();
            let exit = entry(
                &[argument.into()],
                |identifier| {
                    assert_eq!(identifier, expected);
                    Some(some_layout())
                },
                &mut output,
            );
            assert_eq!(exit, Some(ExitCode::SUCCESS));
            assert_eq!(KeyboardLayout::decode(&output), Some(some_layout()));
        }

        let mut output = Vec::new();
        assert_eq!(
            entry(&[ARG.into()], |_| None, &mut output),
            Some(ExitCode::FAILURE)
        );
        let mixed = [ARG.into(), "--subc".into()];
        assert_eq!(
            entry(
                &mixed,
                |_| panic!("a mixed call reads nothing"),
                &mut output
            ),
            Some(ExitCode::from(2))
        );
        for other in ["--help", "--keyboard-layout-copying"] {
            let other = [other.into()];
            assert_eq!(entry(&other, |_| unreachable!(), &mut output), None);
        }
        assert!(output.is_empty());
    }
}
