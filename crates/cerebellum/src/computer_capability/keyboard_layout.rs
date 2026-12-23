//! Reads what the keys type in the person's keyboard layouts, by asking a
//! short-lived copy of this program.
//!
//! macOS allows its layout functions only on a process's main thread, and in
//! a process without an event loop they keep describing the layout of the first
//! call, however often the person switches. This module is such a process. A
//! copy that has just started has a free main thread and sees the layout as it
//! is now, and if a system function crashes, only the copy is gone.

use std::{
    ffi::OsString,
    io::{self, ErrorKind, Read, Write},
    path::Path,
    process::{self, ExitCode},
    sync::Arc,
    time::Instant,
};

use cerebellum_ability::helper_server::{Transport, UnixTransport};
use cerebellum_computer::platform::key_layout::{KeyboardLayout, KeyboardLayouts};
use cerebellum_computer::platform::macos::KeyboardLayoutReader;
use cerebellum_macos::{executed_image_identity, installed_image_identity, ExecutedImageIdentity};

const ARG: &str = "--keyboard-layout-copy";

/// The copy's side: print the layouts and end. `None` when the arguments ask
/// for something else. Internal, not a management operation or a tool.
pub fn keyboard_layout_entry(args: &[OsString]) -> Option<ExitCode> {
    entry(
        args,
        |identifier| {
            let current = cerebellum_macos::keyboard_layout_characters(identifier)?;
            let layouts = |characters: Vec<Vec<u16>>| -> Option<Vec<_>> {
                characters
                    .into_iter()
                    .map(KeyboardLayout::from_characters)
                    .collect()
            };
            let enabled =
                cerebellum_macos::enabled_keyboard_layout_characters(KeyboardLayouts::MAXIMUM)?;
            KeyboardLayouts::new(
                KeyboardLayout::from_characters(current)?,
                layouts(enabled)?,
                cerebellum_macos::input_source_follows_document(),
            )?
            .with_input_methods(cerebellum_macos::input_method_is_enabled(), || {
                layouts(cerebellum_macos::input_method_layout_characters(
                    KeyboardLayouts::INPUT_METHOD_MAXIMUM,
                )?)
            })
        },
        io::stdout().lock(),
    )
}

fn entry(
    args: &[OsString],
    read: impl FnOnce(Option<&str>) -> Option<KeyboardLayouts>,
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
    let printed = read(identifier.as_deref()).is_some_and(|layouts| {
        output
            .write_all(&layouts.encode())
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
        keyboard_layouts_from_copy(&executable, &running, identifier, deadline)
    }))
}

/// Start `executable` if it still is `expected`, and read the layouts it prints.
#[doc(hidden)]
pub fn keyboard_layouts_from_copy(
    executable: &Path,
    expected: &ExecutedImageIdentity,
    identifier: Option<&str>,
    deadline: Instant,
) -> Option<KeyboardLayouts> {
    let argument = identifier.map_or_else(|| ARG.into(), |name| format!("{ARG}={name}").into());
    let (child, output) =
        cerebellum_macos::spawn_barred_stdout_until(executable, argument, deadline).ok()?;
    let mut output = UnixTransport::new(output).ok()?;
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
    let answer = read_answer(&mut output, deadline)?;
    if child.exit_status_until(deadline) != Some(0) {
        return None;
    }
    // The copy has ended, so whatever it wrote after its answer is here now.
    let mut output = output.stream();
    output.set_nonblocking(true).ok()?;
    let ended = match output.read(&mut [0]) {
        Ok(length) => length == 0,
        Err(error) => error.kind() == ErrorKind::WouldBlock,
    };
    ended.then(|| KeyboardLayouts::decode(&answer)).flatten()
}

/// Read as many bytes as the beginning of the answer announces, and no more
/// than the largest one has. The copy may still be writing: an answer with
/// several layouts is longer than the stream's buffer.
fn read_answer(output: &mut UnixTransport, deadline: Instant) -> Option<Vec<u8>> {
    let mut answer = vec![0; KeyboardLayouts::START_LENGTH];
    read_exactly(output, &mut answer, deadline)?;
    answer.resize(KeyboardLayouts::encoded_length(&answer)?, 0);
    read_exactly(
        output,
        &mut answer[KeyboardLayouts::START_LENGTH..],
        deadline,
    )?;
    Some(answer)
}

fn read_exactly(output: &mut UnixTransport, mut free: &mut [u8], deadline: Instant) -> Option<()> {
    while !free.is_empty() {
        match output.read(free, deadline) {
            Ok(0) => return None,
            Ok(length) => free = &mut free[length..],
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use std::{os::unix::net::UnixStream, time::Duration};

    use super::*;

    fn layout(first: u16) -> KeyboardLayout {
        KeyboardLayout::from_characters((first..first + 16 * 128).collect()).unwrap()
    }

    fn some_layouts() -> KeyboardLayouts {
        KeyboardLayouts::new(layout(1), vec![layout(0), layout(1)], Some(false))
            .and_then(|menu| menu.with_input_methods(Some(true), || Some(vec![layout(2)])))
            .unwrap()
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
                    Some(some_layouts())
                },
                &mut output,
            );
            assert_eq!(exit, Some(ExitCode::SUCCESS));
            assert_eq!(KeyboardLayouts::decode(&output), Some(some_layouts()));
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

    /// The copy is often gone before its answer is read.
    #[test]
    fn an_answer_is_read_after_the_copy_has_ended() {
        let bytes = some_layouts().encode();
        let (reader, mut writer) = UnixStream::pair().unwrap();
        writer.write_all(&bytes[..4096]).unwrap();
        drop(writer);
        let mut reader = UnixTransport::new(reader).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut free = vec![0; 4096];
        read_exactly(&mut reader, &mut free, deadline).expect("all of it is there");
        assert_eq!(free, bytes[..4096]);
        assert_eq!(read_exactly(&mut reader, &mut [0], deadline), None);
    }

    /// An answer longer than the stream's buffer arrives while the copy still
    /// writes it, and one that never ends or never comes stops at the deadline.
    #[test]
    fn an_answer_is_read_as_far_as_it_announces() {
        let largest: Vec<_> = (0..16).map(layout).collect();
        let input_methods = (100..100 + KeyboardLayouts::INPUT_METHOD_MAXIMUM as u16).map(layout);
        let layouts = KeyboardLayouts::new(layout(3), largest, None)
            .and_then(|menu| menu.with_input_methods(None, || Some(input_methods.collect())))
            .unwrap();
        let answer = |written: Vec<u8>, close: bool| {
            let (reader, mut writer) = UnixStream::pair().unwrap();
            let mut reader = UnixTransport::new(reader).unwrap();
            let writing = std::thread::spawn(move || {
                let _ = writer.write_all(&written);
                (!close).then_some(writer)
            });
            // Only a copy that never closes its end is waited for in vain. A
            // busy computer may need long for all the others.
            let limit = Duration::from_millis(if close { 30_000 } else { 200 });
            let read = read_answer(&mut reader, Instant::now() + limit);
            drop(reader);
            writing.join().unwrap();
            read
        };
        let bytes = layouts.encode();
        assert_eq!(bytes.len(), KeyboardLayouts::START_LENGTH + 64 * 4096);
        assert_eq!(answer(bytes.clone(), true), Some(bytes.clone()));
        let longer = [bytes.clone(), vec![0; 100_000]].concat();
        assert_eq!(answer(longer, true), Some(bytes.clone()));
        let cut = bytes[..bytes.len() - 1].to_vec();
        assert_eq!(answer(cut.clone(), true), None);
        assert_eq!(answer(cut, false), None);
        assert_eq!(answer(Vec::new(), false), None);
        assert_eq!(answer(vec![b'x'; 300_000], true), None);
    }
}
